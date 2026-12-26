//! The native inner loop of a platform project, per its ADR-0600. The auth stack and the edge run as host processes,
//! on configuration rendered from the charts with the values files of the local ApplicationSets.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use regex::Regex;
use saphyr::{MarkedYaml, Scalar, YamlData};
use serde_json::{Map, Value, json};
use tabkit_core::yaml;

use super::exec;

/// Where the rendered files and the state of the processes live, under the root of the project.
pub const DIR: &str = ".tabkit/native";
const PLATFORM_APPSET: &str = "infra/gitops/local-bootstrap/appset-platform.yaml";
const SERVICE_CHART: &str = "infra/helm/service";
const SERVICE_VALUES: &str = "infra/gitops/services/local";
const GATEWAY: &str = "infra/gateway";
const ORY_CHART: &str = "infra/helm/platform/ory";
const OPENFGA_CHART: &str = "infra/helm/platform/openfga";

/// The local port of each in-cluster address that the inner loop runs. A service's port comes from its registry.
const FIXED: &[(&str, u16)] = &[
    ("ory-kratos-public", 4433),
    ("ory-kratos-admin", 4434),
    ("ory-oathkeeper-api", 4456),
    ("ory-hydra-public", 4444),
    ("ory-hydra-admin", 4445),
    ("frontend-server", 3000),
    ("openfga", 18080),
];
/// The port of the API mock, which takes every `/api` route when it runs.
pub const MOCK_PORT: u16 = 4010;
/// The edge port, the same as the full tier's, so the rendered origins stay as they are.
pub const EDGE_PORT: u16 = 8443;

/// The JSON form of a YAML node. Scalars keep their type, so a rendered object converts with no loss.
fn to_json(node: &MarkedYaml<'_>) -> Value {
    match &node.data {
        YamlData::Value(Scalar::String(s)) => Value::String(s.to_string()),
        YamlData::Value(Scalar::Integer(n)) => json!(n),
        YamlData::Value(Scalar::FloatingPoint(n)) => json!(f64::from(*n)),
        YamlData::Value(Scalar::Boolean(b)) => Value::Bool(*b),
        YamlData::Sequence(items) => Value::Array(items.iter().map(to_json).collect()),
        YamlData::Mapping(map) => Value::Object(
            map.iter()
                .filter_map(|(k, v)| yaml::text(k).map(|k| (k, to_json(v))))
                .collect::<Map<_, _>>(),
        ),
        _ => Value::Null,
    }
}

/// Every object of a multi-document text, as JSON.
fn objects(text: &str) -> Result<Vec<Value>> {
    Ok(yaml::load(text)?
        .iter()
        .map(to_json)
        .filter(Value::is_object)
        .collect())
}

/// Every string in a JSON tree, depth first.
fn strings(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::String(s) => out.push(s.clone()),
        Value::Array(items) => items.iter().for_each(|v| strings(v, out)),
        Value::Object(map) => map.values().for_each(|v| strings(v, out)),
        _ => {}
    }
}

/// The Helm arguments of a chart's ApplicationSet: its value files, then its file parameters, from the chart's folder.
fn helm_arguments(appsets: &[Value], chart: &str, env: &str) -> Result<Vec<String>> {
    let set = appsets
        .iter()
        .find(|set| {
            let mut all = Vec::new();
            strings(&set["spec"]["generators"], &mut all);
            all.iter().any(|s| s == chart)
        })
        .with_context(|| format!("no ApplicationSet lists {chart}"))?;
    let helm = &set["spec"]["template"]["spec"]["source"]["helm"];
    let mut args = Vec::new();
    for file in helm["valueFiles"].as_array().into_iter().flatten() {
        let file = file.as_str().context("a value file is not a string")?;
        args.extend(["-f".to_string(), file.replace("{{ .env }}", env)]);
    }
    for param in helm["fileParameters"].as_array().into_iter().flatten() {
        let (Some(name), Some(path)) = (param["name"].as_str(), param["path"].as_str()) else {
            bail!("a file parameter of {chart} has no name or path");
        };
        args.extend(["--set-file".to_string(), format!("{name}={path}")]);
    }
    Ok(args)
}

fn helm_template(release: &str, chart: &str, args: &[String]) -> Result<String> {
    let mut all: Vec<&str> = vec!["template", release, ".", "-n", "platform"];
    all.extend(args.iter().map(String::as_str));
    let out = std::process::Command::new("helm")
        .args(&all)
        .current_dir(chart)
        .output()
        .context("cannot run helm")?;
    if !out.status.success() {
        bail!(
            "helm template {chart} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The local address of each in-cluster service name.
fn addresses(ports: &str) -> BTreeMap<String, u16> {
    let mut map: BTreeMap<String, u16> =
        FIXED.iter().map(|(n, p)| ((*n).to_string(), *p)).collect();
    for line in ports.lines() {
        if let Some((name, port)) = line.trim().split_once(':')
            && let Ok(port) = port.parse::<u16>()
            && name.bytes().all(|b| b.is_ascii_lowercase() || b == b'-')
        {
            map.insert(format!("{name}-server"), port);
        }
    }
    map
}

/// Rewrites each in-cluster address to its local one, and each mounted file to the rendered copy.
/// An in-cluster address with no local port is an error, so no rendered file keeps one.
fn localise(text: &str, ports: &BTreeMap<String, u16>, dir: &Path) -> Result<String> {
    let address = Regex::new(r"http://([a-z0-9-]+)\.platform\.svc\.cluster\.local(?::\d+)?")?;
    let mut missing = Vec::new();
    let text = address.replace_all(text, |c: &regex::Captures<'_>| {
        if let Some(port) = ports.get(&c[1]) {
            format!("http://127.0.0.1:{port}")
        } else {
            missing.push(c[1].to_string());
            c[0].to_string()
        }
    });
    if !missing.is_empty() {
        missing.sort();
        missing.dedup();
        bail!("no local port for {}", missing.join(", "));
    }
    let mount = Regex::new(r"file:///etc/[a-z]+/([A-Za-z0-9._-]+)")?;
    Ok(mount
        .replace_all(&text, |c: &regex::Captures<'_>| {
            format!("file://{}", dir.join(&c[1]).display())
        })
        .into_owned())
}

/// Kratos reaches the edge in the cluster on 443. The native edge listens on its own port, so a Kratos setting that
/// names the edge host, such as the common-password `haveibeenpwned_host`, gets that port.
fn to_native_edge(text: &str, domain: &str) -> Result<String> {
    let host = Regex::new(&format!(
        r"(?m)^(\s*haveibeenpwned_host:\s*){}/",
        regex::escape(domain)
    ))?;
    Ok(host
        .replace_all(text, format!("${{1}}{domain}:{EDGE_PORT}/").as_str())
        .into_owned())
}

/// Each `localtest.me` host that a rendered file names, and that is not `domain` or under it. The edge, the cookies,
/// and the redirects work only on the host of `DOMAIN`. So the local values must name it too.
fn foreign_hosts(text: &str, domain: &str) -> Result<Vec<String>> {
    let host = Regex::new(r"\b(?:[a-z0-9-]+\.)+localtest\.me\b")?;
    let under = format!(".{domain}");
    let mut out: Vec<String> = host
        .find_iter(text)
        .map(|m| m.as_str().to_string())
        .filter(|h| h != domain && !h.ends_with(&under))
        .collect();
    out.sort();
    out.dedup();
    Ok(out)
}

/// The names of the edge certificate: the host of `DOMAIN`, its product subdomains, and the ops tier.
fn certificate_names(domain: &str) -> [String; 3] {
    [
        domain.to_string(),
        format!("*.{domain}"),
        format!("*.ops.{domain}"),
    ]
}

/// The files of the named ConfigMaps, by file name.
fn config_files(objects: &[Value], names: &[&str]) -> BTreeMap<String, String> {
    objects
        .iter()
        .filter(|o| o["kind"] == "ConfigMap")
        .filter(|o| names.iter().any(|n| o["metadata"]["name"] == *n))
        .filter_map(|o| o["data"].as_object())
        .flatten()
        .filter_map(|(file, body)| body.as_str().map(|b| (file.clone(), b.to_string())))
        .collect()
}

/// The Traefik file configuration of the committed `Middleware` and `IngressRoute` objects.
/// A middleware is copied as it is. A route whose upstream or gate has no local port is left out, such as an ops tool.
/// With the mock, every `/api` route goes to the mock, as the in-cluster mock took `/api`.
fn edge(
    objects: &[Value],
    ports: &BTreeMap<String, u16>,
    mock: bool,
    cert: &Path,
    key: &Path,
) -> Result<Value> {
    let mut middlewares = Map::new();
    let mut routers = Map::new();
    let mut services = Map::new();
    let mut absent = Vec::new();
    for o in objects.iter().filter(|o| o["kind"] == "Middleware") {
        let name = o["metadata"]["name"]
            .as_str()
            .context("a Middleware has no name")?;
        let mut spec = o["spec"].clone();
        if let Some(address) = spec.pointer_mut("/forwardAuth/address")
            && let Some(text) = address.as_str()
        {
            // A gate that the inner loop does not run, such as the design-preview gate, leaves with its routes.
            let Ok(local) = localise(text, ports, Path::new("")) else {
                absent.push(name.to_string());
                continue;
            };
            *address = Value::String(local);
        }
        middlewares.insert(name.to_string(), spec);
    }
    for o in objects.iter().filter(|o| o["kind"] == "IngressRoute") {
        let name = o["metadata"]["name"]
            .as_str()
            .context("an IngressRoute has no name")?;
        for (i, route) in o["spec"]["routes"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
        {
            let rule = route["match"].as_str().context("a route has no match")?;
            let upstream = route["services"][0]["name"].as_str().unwrap_or_default();
            let names: Vec<String> = route["middlewares"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|m| m["name"].as_str().map(str::to_string))
                .collect();
            if names.iter().any(|m| absent.contains(m)) {
                continue;
            }
            for m in &names {
                if !middlewares.contains_key(m) {
                    bail!(
                        "route {name} names the middleware {m}, which no committed object defines"
                    );
                }
            }
            let api = rule.contains("PathPrefix(`/api/") && ports.contains_key(upstream);
            let port = if mock && api {
                Some(MOCK_PORT)
            } else {
                ports.get(upstream).copied()
            };
            let Some(port) = port else { continue };
            let service = format!("{upstream}-{port}");
            services.insert(
                service.clone(),
                json!({ "loadBalancer": { "servers": [{ "url": format!("http://127.0.0.1:{port}") }] } }),
            );
            let mut router = json!({
                "rule": rule,
                "entryPoints": ["websecure"],
                "middlewares": names,
                "service": service,
                "tls": {},
            });
            if let Some(priority) = route.get("priority").filter(|p| !p.is_null()) {
                router["priority"] = priority.clone();
            }
            routers.insert(format!("{name}-{i}"), router);
        }
    }
    let used: Vec<String> = routers
        .values()
        .flat_map(|r| r["middlewares"].as_array().cloned().unwrap_or_default())
        .filter_map(|m| m.as_str().map(str::to_string))
        .collect();
    middlewares.retain(|k, _| used.contains(k));
    Ok(json!({
        "http": { "routers": routers, "middlewares": middlewares, "services": services },
        "tls": { "certificates": [{ "certFile": cert.display().to_string(), "keyFile": key.display().to_string() }] },
    }))
}

/// The seed Job of the OpenFGA chart as a host command: its script, its environment, and the model it mounts.
/// The script runs unchanged apart from the address and the path of the model.
fn openfga_seed(objects: &[Value], ports: &BTreeMap<String, u16>, dir: &Path) -> Result<Value> {
    let job = objects
        .iter()
        .find(|o| o["kind"] == "Job" && o["metadata"]["name"] == "openfga-seed")
        .context("the openfga chart rendered no openfga-seed Job")?;
    let container = &job["spec"]["template"]["spec"]["containers"][0];
    let script = container["command"]
        .as_array()
        .and_then(|c| c.last())
        .and_then(Value::as_str)
        .context("the seed Job has no script")?;
    let model = config_files(objects, &["openfga-model"])
        .remove("model.json")
        .context("the openfga chart rendered no openfga-model")?;
    fs::write(dir.join("model.json"), model)?;
    let script = localise(script, ports, dir)?.replace(
        "/model/model.json",
        &dir.join("model.json").display().to_string(),
    );
    let mut env = Map::new();
    for e in container["env"].as_array().into_iter().flatten() {
        let name = e["name"].as_str().context("a seed variable has no name")?;
        // The key that the cluster reads from a Secret is the preshared key of the local OpenFGA.
        let value = e["value"].as_str().unwrap_or("dev");
        env.insert(name.to_string(), Value::String(value.to_string()));
    }
    Ok(json!({ "script": script, "env": env }))
}

/// Runs the OpenFGA seed that `render` took from the chart.
fn seed_openfga(dir: &Path) -> Result<()> {
    let seed: Value = serde_json::from_str(&fs::read_to_string(dir.join("openfga-seed.json"))?)?;
    let mut command = std::process::Command::new("sh");
    command.args([
        "-ceu",
        seed["script"].as_str().context("the seed has no script")?,
    ]);
    for (k, v) in seed["env"].as_object().into_iter().flatten() {
        command.env(k, v.as_str().unwrap_or_default());
    }
    let out = command.output().context("cannot run sh")?;
    if !out.status.success() {
        bail!(
            "the OpenFGA seed failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

/// Renders the configuration of the inner loop into `DIR`, and returns the rendered file names.
pub fn render(mock: bool) -> Result<Vec<String>> {
    let domain = super::domain();
    let dir = std::env::current_dir()?.join(DIR);
    fs::create_dir_all(&dir)?;
    let ports = addresses(
        &fs::read_to_string("scripts/lib/ports.sh").context("cannot read scripts/lib/ports.sh")?,
    );
    let appsets = objects(
        &fs::read_to_string(PLATFORM_APPSET)
            .with_context(|| format!("cannot read {PLATFORM_APPSET}"))?,
    )?;

    let ory = objects(&helm_template(
        "ory",
        ORY_CHART,
        &helm_arguments(&appsets, ORY_CHART, "local")?,
    )?)?;
    let files = config_files(
        &ory,
        &[
            "ory-kratos-config",
            "ory-oathkeeper-config",
            "ory-oathkeeper-rules",
        ],
    );
    for need in ["kratos.yaml", "config.yaml", "access-rules.json"] {
        if !files.contains_key(need) {
            bail!("the ory chart rendered no {need}");
        }
    }
    let mut written = Vec::new();
    for (file, body) in &files {
        let out = if file == "config.yaml" {
            "oathkeeper.yaml"
        } else {
            file.as_str()
        };
        let mut text = localise(body, &ports, &dir)?;
        if file == "kratos.yaml" {
            text = to_native_edge(&text, &domain)?;
        }
        check_hosts(out, &text, &domain)?;
        fs::write(dir.join(out), text)?;
        written.push(out.to_string());
    }

    let openfga = objects(&helm_template(
        "openfga",
        OPENFGA_CHART,
        &helm_arguments(&appsets, OPENFGA_CHART, "local")?,
    )?)?;
    fs::write(
        dir.join("openfga-seed.json"),
        serde_json::to_string_pretty(&openfga_seed(&openfga, &ports, &dir)?)?,
    )?;
    written.push("openfga-seed.json".to_string());

    let mut routes = Vec::new();
    for entry in fs::read_dir(GATEWAY)? {
        let path = entry?.path();
        if path.extension().is_some_and(|e| e == "yaml") {
            routes.extend(objects(&fs::read_to_string(&path)?)?);
        }
    }
    let mut values: Vec<PathBuf> = fs::read_dir(format!("{SERVICE_VALUES}/values"))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "yaml"))
        .collect();
    values.sort();
    for file in values {
        let release = file
            .file_stem()
            .and_then(|s| s.to_str())
            .context("a values file has no name")?;
        let args = [
            "-f".to_string(),
            "../../gitops/services/local/shared.yaml".to_string(),
            "-f".to_string(),
            format!("../../gitops/services/local/values/{release}.yaml"),
        ];
        routes.extend(objects(&helm_template(release, SERVICE_CHART, &args)?)?);
    }
    let routes: Vec<Value> = routes
        .into_iter()
        .filter(|o| o["kind"] == "Middleware" || o["kind"] == "IngressRoute")
        .collect();
    let config = edge(
        &routes,
        &ports,
        mock,
        &dir.join("tls.crt"),
        &dir.join("tls.key"),
    )?;
    let edge_text = serde_json::to_string_pretty(&config)?;
    check_hosts("edge.yaml", &edge_text, &domain)?;
    // A rename is atomic, so the watching edge never reads a half-written file.
    fs::write(dir.join("edge.yaml.new"), edge_text)?;
    fs::rename(dir.join("edge.yaml.new"), dir.join("edge.yaml"))?;
    written.push("edge.yaml".to_string());
    Ok(written)
}

/// Fails when a rendered file names a host other than the host of `DOMAIN`.
fn check_hosts(file: &str, text: &str, domain: &str) -> Result<()> {
    let foreign = foreign_hosts(text, domain)?;
    if !foreign.is_empty() {
        bail!(
            "{file} names {}, and DOMAIN is {domain}. Set DOMAIN to the host of the local values",
            foreign.join(", ")
        );
    }
    Ok(())
}

/// The databases of the inner loop: one for each service whose `.env.example` names a `DATABASE_URL`, and Kratos's.
fn databases() -> Result<Vec<String>> {
    let mut out = vec!["kratos".to_string()];
    let url = Regex::new(r"(?m)^DATABASE_URL=postgres://[^/]+/([a-z_]+)")?;
    for entry in fs::read_dir("services")? {
        let path = entry?.path();
        let Ok(env) = fs::read_to_string(path.join(".env.example")) else {
            continue;
        };
        if let Some(c) = url.captures(&env) {
            out.push(c[1].to_string());
        }
    }
    out.sort();
    out.dedup();
    Ok(out)
}

/// The services that run a server natively, by their registered port.
fn servers(ports: &BTreeMap<String, u16>) -> Vec<(String, u16)> {
    ports
        .iter()
        .filter_map(|(name, port)| {
            let service = name.strip_suffix("-server")?;
            Path::new("services")
                .join(service)
                .join("cmd/server")
                .is_dir()
                .then(|| (service.to_string(), *port))
        })
        .collect()
}

/// The secrets of the local Kratos: created once, random, and kept in `DIR`.
fn kratos_secrets(dir: &Path) -> Result<Vec<(String, String)>> {
    let file = dir.join("kratos.env");
    if !file.is_file() {
        let random = |n: usize| -> Result<String> {
            let hex = exec::output("openssl", &["rand", "-hex", &n.to_string()])?;
            Ok(hex.trim().chars().take(n).collect())
        };
        fs::write(
            &file,
            format!(
                "SECRETS_DEFAULT={}\nSECRETS_COOKIE={}\nSECRETS_CIPHER={}\n",
                random(32)?,
                random(32)?,
                random(32)?
            ),
        )?;
    }
    Ok(fs::read_to_string(&file)?
        .lines()
        .filter_map(|l| {
            l.split_once('=')
                .map(|(k, v)| (k.to_string(), v.to_string()))
        })
        .collect())
}

/// The certificate and key of the machine's mkcert CA, created on first use. Both local tiers issue from it,
/// so a browser trusts both after one `mkcert -install`.
pub fn local_ca() -> Result<(PathBuf, PathBuf)> {
    let root = PathBuf::from(exec::output("mkcert", &["-CAROOT"])?.trim());
    let (cert, key) = (root.join("rootCA.pem"), root.join("rootCA-key.pem"));
    if !cert.is_file() || !key.is_file() {
        // mkcert creates the CA before it issues the first certificate. The throwaway one goes with its folder.
        let scratch = std::env::temp_dir().join(format!("tabkit-ca-{}", std::process::id()));
        fs::create_dir_all(&scratch)?;
        let (c, k) = (scratch.join("c.pem"), scratch.join("k.pem"));
        let made = exec::output(
            "mkcert",
            &[
                "-cert-file",
                &c.display().to_string(),
                "-key-file",
                &k.display().to_string(),
                "localhost",
            ],
        );
        fs::remove_dir_all(&scratch)?;
        made?;
        eprintln!(
            "  created the local CA in {}. Run `mkcert -install` once, so the browser trusts it",
            root.display()
        );
    }
    Ok((cert, key))
}

/// The certificate of the edge, from the mkcert CA of the machine. It is issued on each start, because a kept one can
/// come from an earlier CA, and then no client trusts the edge.
fn certificate(dir: &Path, domain: &str) -> Result<()> {
    let (cert, key) = (dir.join("tls.crt"), dir.join("tls.key"));
    local_ca()?;
    let (c, k) = (cert.display().to_string(), key.display().to_string());
    let names = certificate_names(domain);
    let mut args = vec!["-cert-file", &c, "-key-file", &k];
    args.extend(names.iter().map(String::as_str));
    exec::output("mkcert", &args)?;
    Ok(())
}

fn env_list(pairs: &[(String, String)]) -> Value {
    Value::Array(
        pairs
            .iter()
            .map(|(k, v)| Value::String(format!("{k}={v}")))
            .collect(),
    )
}

/// The process-compose project of the inner loop. The floor starts with it. The rest is disabled until a recipe asks.
fn project(root: &Path, dir: &Path, ports: &BTreeMap<String, u16>) -> Result<Value> {
    let d = dir.display();
    let mut kratos_env = kratos_secrets(dir)?;
    kratos_env.extend([
        (
            "DSN".to_string(),
            "postgres://dev@127.0.0.1:5432/kratos?sslmode=disable".to_string(),
        ),
        (
            "COURIER_SMTP_CONNECTION_URI".to_string(),
            "smtp://127.0.0.1:1025/?disable_starttls=true".to_string(),
        ),
        ("SQA_OPT_OUT".to_string(), "true".to_string()),
        // The edge certificate comes from the mkcert CA. Go reads SSL_CERT_DIR besides the system bundle.
        (
            "SSL_CERT_DIR".to_string(),
            local_ca()?
                .0
                .parent()
                .context("the mkcert CA has no folder")?
                .display()
                .to_string(),
        ),
    ]);
    let creates: Vec<String> = databases()?
        .iter()
        .map(|db| format!("createdb -h 127.0.0.1 -U dev {db} 2>/dev/null || true"))
        .collect();
    let http = |port: u16, path: &str| json!({ "http_get": { "host": "127.0.0.1", "port": port, "path": path }, "period_seconds": 1, "timeout_seconds": 2, "failure_threshold": 120 });
    let tcp = |port: u16| json!({ "exec": { "command": format!("bash -c 'echo > /dev/tcp/127.0.0.1/{port}'") }, "period_seconds": 1, "failure_threshold": 300 });
    let healthy = |name: &str| json!({ name: { "condition": "process_healthy" } });
    let mut processes = json!({
        "postgres": {
            "command": format!("[ -d {d}/pg ] || initdb -D {d}/pg -U dev --auth=trust >/dev/null; exec postgres -D {d}/pg -p 5432 -k {d} -c listen_addresses=127.0.0.1"),
            "readiness_probe": { "exec": { "command": "pg_isready -h 127.0.0.1 -p 5432 -U dev" }, "period_seconds": 1, "failure_threshold": 60 },
            "shutdown": { "signal": 2 },
        },
        "databases": {
            "command": creates.join("; "),
            "depends_on": healthy("postgres"),
            "availability": { "restart": "no" },
        },
        "kratos-migrate": {
            "command": format!("kratos migrate sql -e --yes -c {d}/kratos.yaml"),
            "environment": env_list(&kratos_env),
            "depends_on": { "databases": { "condition": "process_completed_successfully" } },
            "availability": { "restart": "no" },
        },
        "kratos": {
            "command": format!("kratos serve -c {d}/kratos.yaml"),
            "environment": env_list(&kratos_env),
            "depends_on": { "kratos-migrate": { "condition": "process_completed_successfully" } },
            "readiness_probe": http(4434, "/health/ready"),
        },
        "oathkeeper": {
            "command": format!("oathkeeper serve -c {d}/oathkeeper.yaml"),
            "depends_on": healthy("kratos"),
            "readiness_probe": http(4456, "/health/ready"),
        },
        "mailpit": {
            "command": "mailpit --smtp 127.0.0.1:1025 --listen 127.0.0.1:8025",
            "readiness_probe": tcp(1025),
        },
        "edge": {
            "command": format!("traefik --configFile={d}/traefik.yaml"),
            "depends_on": healthy("oathkeeper"),
            "readiness_probe": tcp(EDGE_PORT),
        },
        "temporal": {
            "command": "temporal server start-dev --ip 127.0.0.1 --port 7233 --ui-port 8233 --log-level warn",
            "disabled": true,
            "readiness_probe": tcp(7233),
        },
        "openfga": {
            "command": "openfga run --datastore-engine memory --authn-method preshared --authn-preshared-keys dev --http-addr 127.0.0.1:18080 --grpc-addr 127.0.0.1:18081 --playground-enabled=false --metrics-enabled=false",
            "disabled": true,
            "readiness_probe": http(18080, "/healthz"),
        },
        "mock": {
            "command": format!("prism mock -h 127.0.0.1 -p {MOCK_PORT} --multiprocess false {}", root.join("apps/frontend/public/devportal/openapi/internal.json").display()),
            "disabled": true,
            "readiness_probe": tcp(MOCK_PORT),
        },
    });
    for (service, port) in servers(ports) {
        // As the init container does in the cluster, the migrations run before the server.
        let dir = root.join("services").join(&service);
        let command = if dir.join("migrations").is_dir() {
            "just migrate && just server"
        } else {
            "just server"
        };
        processes[format!("svc-{service}")] = json!({
            "command": command,
            "working_dir": root.join("services").join(&service).display().to_string(),
            // Every pod binds its admin server on :9090. On one host, each service takes its port plus 1000.
            "environment": [format!("ADMIN_ADDR=127.0.0.1:{}", port + 1000)],
            "disabled": true,
            "readiness_probe": tcp(port),
        });
    }
    Ok(json!({ "version": "0.5", "processes": processes }))
}

fn compose(dir: &Path, args: &[&str]) -> Result<String> {
    let socket = dir.join("compose.sock").display().to_string();
    let mut all = vec!["-U", "-u", socket.as_str()];
    all.extend_from_slice(args);
    exec::output("process-compose", &all)
}

fn running(dir: &Path) -> bool {
    dir.join("compose.sock").exists() && compose(dir, &["process", "list"]).is_ok()
}

fn port_open(port: u16) -> bool {
    std::net::TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), Duration::from_millis(300))
        .is_ok()
}

/// The floor processes that ended without success, from the process list.
fn failed(list: &Value) -> Vec<String> {
    list.as_array()
        .into_iter()
        .flatten()
        .filter(|p| p["status"] == "Skipped" || (p["status"] == "Completed" && p["exit_code"] != 0))
        .filter_map(|p| p["name"].as_str().map(str::to_string))
        .collect()
}

/// Waits until the edge answers. A floor process that ends without success stops the wait at once.
fn wait_floor(dir: &Path) -> Result<()> {
    for _ in 0..720 {
        if port_open(EDGE_PORT) {
            return Ok(());
        }
        let list: Value = serde_json::from_str(&compose(dir, &["process", "list", "-o", "json"])?)?;
        let dead = failed(&list);
        if !dead.is_empty() {
            bail!(
                "the inner loop did not start: {} failed. `just native-logs <process>` shows why",
                dead.join(", ")
            );
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    bail!("the edge did not answer on port {EDGE_PORT} in 180s")
}

/// Starts the floor: Postgres, Kratos, Oathkeeper, Mailpit, and the edge. A second call only renders again.
fn up(mock: bool) -> Result<()> {
    let root = std::env::current_dir()?;
    let dir = root.join(DIR);
    render(mock)?;
    if running(&dir) {
        println!("✓ the inner loop runs. The edge reloads the rendered routes");
        return Ok(());
    }
    if port_open(EDGE_PORT) {
        bail!(
            "port {EDGE_PORT} is taken, most likely by the full tier. Only one tier serves at a time: run `just cluster-stop` first"
        );
    }
    certificate(&dir, &super::domain())?;
    let ports = addresses(&fs::read_to_string("scripts/lib/ports.sh")?);
    let traefik = json!({
        "entryPoints": { "websecure": { "address": format!("127.0.0.1:{EDGE_PORT}") } },
        "providers": { "file": { "filename": dir.join("edge.yaml").display().to_string(), "watch": true } },
        "log": { "level": "WARN" },
    });
    fs::write(
        dir.join("traefik.yaml"),
        serde_json::to_string_pretty(&traefik)?,
    )?;
    fs::write(
        dir.join("compose.yaml"),
        serde_json::to_string_pretty(&project(&root, &dir, &ports)?)?,
    )?;
    let socket = dir.join("compose.sock").display().to_string();
    let log = dir.join("compose.log").display().to_string();
    let config = dir.join("compose.yaml").display().to_string();
    let started = std::time::Instant::now();
    exec::output(
        "process-compose",
        &[
            "up",
            "-f",
            &config,
            "-D",
            "-U",
            "-u",
            &socket,
            "-L",
            &log,
            "--disable-dotenv",
            "--keep-project",
            "--ordered-shutdown",
        ],
    )?;
    wait_floor(&dir)?;
    seed()?;
    println!(
        "✓ the inner loop is up in {:.1}s at https://{}:{EDGE_PORT}",
        started.elapsed().as_secs_f64(),
        super::domain()
    );
    Ok(())
}

/// The port that tells a component is up.
fn ready_port(name: &str, ports: &BTreeMap<String, u16>) -> Option<u16> {
    match name {
        "temporal" => Some(7233),
        "openfga" => Some(18080),
        "mock" => Some(MOCK_PORT),
        _ => name
            .strip_prefix("svc-")
            .and_then(|s| ports.get(&format!("{s}-server")).copied()),
    }
}

/// Starts one disabled process of the project, such as `temporal` or `svc-catalog`, and waits for it.
fn start(name: &str) -> Result<()> {
    let dir = std::env::current_dir()?.join(DIR);
    if !running(&dir) {
        up(false)?;
    }
    let ports = addresses(&fs::read_to_string("scripts/lib/ports.sh")?);
    let port = ready_port(name, &ports)
        .with_context(|| format!("{name} is not a process of the inner loop"))?;
    if port_open(port) {
        return Ok(());
    }
    compose(&dir, &["process", "start", name])?;
    for _ in 0..1200 {
        if port_open(port) {
            if name == "openfga" {
                seed_openfga(&dir)?;
            }
            println!("✓ {name} is up on port {port}");
            return Ok(());
        }
        let list: Value =
            serde_json::from_str(&compose(&dir, &["process", "list", "-o", "json"])?)?;
        let ended = list
            .as_array()
            .into_iter()
            .flatten()
            .any(|p| p["name"] == name && p["status"] == "Completed");
        if ended {
            bail!(
                "{name} ended before it answered on port {port}. `just native-logs {name}` shows why"
            );
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    bail!("{name} did not answer on port {port} in 300s");
}

/// Seeds the committed test identities through the Kratos admin API, as `scripts/identity-seed.sh` does in the full tier.
/// The import runs no self-service flow, so the orgs hook runs here when orgs runs.
fn seed() -> Result<()> {
    let list = exec::output(
        "bun",
        &[
            "--silent",
            "-e",
            "console.log(JSON.stringify((await import(\"./test/e2e/fixtures/identities.ts\")).IDENTITIES))",
        ],
    )?;
    let identities: Vec<Value> = serde_json::from_str(list.trim())?;
    let admin = "http://127.0.0.1:4434/admin/identities";
    let orgs = addresses(&fs::read_to_string("scripts/lib/ports.sh")?)
        .get("orgs-server")
        .copied();
    for identity in identities {
        let email = identity["email"]
            .as_str()
            .context("an identity has no email")?;
        let found: Value = serde_json::from_str(&exec::output(
            "curl",
            &["-fsS", &format!("{admin}?credentials_identifier={email}")],
        )?)?;
        let id = if let Some(id) = found[0]["id"].as_str() {
            id.to_string()
        } else {
            let body = json!({
                "schema_id": "user_v1",
                "traits": { "email": email },
                "metadata_public": { "operator": identity["operator"] },
                "credentials": { "password": { "config": { "password": identity["password"] } } },
                "verifiable_addresses": [{ "value": email, "via": "email", "verified": true, "status": "completed" }],
            });
            let made: Value = serde_json::from_str(&exec::output(
                "curl",
                &[
                    "-fsS",
                    "-H",
                    "Content-Type: application/json",
                    "-X",
                    "POST",
                    admin,
                    "-d",
                    &body.to_string(),
                ],
            )?)?;
            made["id"]
                .as_str()
                .context("Kratos returned no id")?
                .to_string()
        };
        if let Some(port) = orgs.filter(|p| port_open(*p)) {
            let body = json!({ "identity_id": id, "email": email }).to_string();
            exec::output(
                "curl",
                &[
                    "-fsS",
                    "-H",
                    "Content-Type: application/json",
                    "-X",
                    "POST",
                    &format!("http://127.0.0.1:{port}/identity-created"),
                    "-d",
                    &body,
                ],
            )?;
        }
    }
    Ok(())
}

/// The components whose native version must equal the vendored subchart's `appVersion`: binary, chart, subchart.
const PINNED: &[(&str, &str, &str)] = &[
    ("kratos", "infra/helm/platform/ory", "kratos"),
    ("oathkeeper", "infra/helm/platform/ory", "oathkeeper"),
    ("traefik", "infra/helm/platform/traefik", "traefik"),
];

/// The differences between the native versions, `name=version` words from the flake, and the subcharts.
fn version_differences(native: &str, charts: &BTreeMap<String, String>) -> Vec<String> {
    let native: BTreeMap<&str, &str> = native
        .split_whitespace()
        .filter_map(|w| w.split_once('='))
        .collect();
    PINNED
        .iter()
        .filter_map(|(name, chart, _)| {
            let want = charts.get(*name).map_or("", |v| v.trim_start_matches('v'));
            let have = native.get(name).copied().unwrap_or("");
            (want != have)
                .then(|| format!("{name}: the inner loop runs {have:?}, and {chart} pins {want:?}"))
        })
        .collect()
}

/// Checks that the inner loop runs the version of Kratos, Oathkeeper, and Traefik that the charts pin.
fn versions() -> Result<()> {
    let native = std::env::var("NATIVE_VERSIONS")
        .context("NATIVE_VERSIONS is not set. The dev shell of the flake sets it")?;
    let mut charts = BTreeMap::new();
    for (name, chart, sub) in PINNED {
        let archive = fs::read_dir(format!("{chart}/charts"))?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .find(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with(&format!("{sub}-")) && n.ends_with(".tgz"))
            })
            .with_context(|| {
                format!("no vendored {sub} chart in {chart}/charts. Run `just helm-vendor`")
            })?;
        let shown = exec::output("helm", &["show", "chart", &archive.display().to_string()])?;
        let app = shown
            .lines()
            .find_map(|l| l.strip_prefix("appVersion:"))
            .context("a subchart has no appVersion")?;
        charts.insert(
            (*name).to_string(),
            app.trim().trim_matches('"').to_string(),
        );
    }
    let wrong = version_differences(&native, &charts);
    if !wrong.is_empty() {
        bail!(
            "{}\n  Bump the nixpkgs pin or the chart, so both run one version",
            wrong.join("\n  ")
        );
    }
    println!("✓ the inner loop runs the versions that the charts pin");
    Ok(())
}

/// `tabkit-ops native <verb>`.
pub fn run(args: &[String]) -> Result<()> {
    let dir = std::env::current_dir()?.join(DIR);
    let mock = args.iter().any(|a| a == "--mock");
    match args.first().map(String::as_str) {
        Some("render") => {
            for file in render(mock)? {
                println!("{DIR}/{file}");
            }
            Ok(())
        }
        Some("up") => up(mock),
        Some("versions") => versions(),
        Some("start") => start(
            args.get(1)
                .context("usage: tabkit-ops native start <process>")?,
        ),
        Some("svc") => start(&format!(
            "svc-{}",
            args.get(1)
                .context("usage: tabkit-ops native svc <service>")?
        )),
        Some("mock") => match args.get(1).map(String::as_str) {
            Some("on") => {
                up(true)?;
                start("mock")
            }
            Some("off") => {
                render(false)?;
                compose(&dir, &["process", "stop", "mock"]).map(|_| ())
            }
            _ => bail!("usage: tabkit-ops native mock on|off"),
        },
        Some("down") => {
            if running(&dir) {
                compose(&dir, &["down"])?;
            }
            println!("✓ the inner loop is down");
            Ok(())
        }
        Some("status") => {
            print!("{}", compose(&dir, &["process", "list", "-o", "wide"])?);
            Ok(())
        }
        Some("logs") => {
            let name = args
                .get(1)
                .context("usage: tabkit-ops native logs <process>")?;
            print!(
                "{}",
                compose(&dir, &["process", "logs", name, "-n", "200"])?
            );
            Ok(())
        }
        _ => bail!("usage: tabkit-ops native render|up|start|svc|mock|down|status|logs|versions"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ports() -> BTreeMap<String, u16> {
        addresses("__LOCAL_PORTS=\"\ncatalog:8081\norders:8082\n\"")
    }

    #[test]
    fn an_address_becomes_local_and_a_mount_becomes_the_rendered_file() {
        let text = "url: http://orders-server.platform.svc.cluster.local/x\nwhoami: http://ory-kratos-public.platform.svc.cluster.local/sessions\nschema: file:///etc/config/user.v1.json\n";
        let out = localise(text, &ports(), Path::new("/r")).unwrap();
        assert_eq!(
            out,
            "url: http://127.0.0.1:8082/x\nwhoami: http://127.0.0.1:4433/sessions\nschema: file:///r/user.v1.json\n"
        );
    }

    #[test]
    fn an_address_with_no_local_port_is_an_error() {
        let err = localise(
            "http://grafana.platform.svc.cluster.local:80",
            &ports(),
            Path::new("/r"),
        )
        .unwrap_err();
        assert!(err.to_string().contains("grafana"), "{err}");
    }

    #[test]
    fn the_appset_of_a_chart_gives_its_value_files_and_file_parameters() {
        let text = r#"
kind: ApplicationSet
spec:
  generators:
    - list: { elements: [{ path: "infra/helm/platform/ory" }] }
  template:
    spec:
      source:
        helm:
          valueFiles: ["../a.yaml", "../{{ .env }}/values.yaml"]
          fileParameters:
            - { name: x.y, path: "../rules.json" }
"#;
        let args =
            helm_arguments(&objects(text).unwrap(), "infra/helm/platform/ory", "local").unwrap();
        assert_eq!(
            args,
            [
                "-f",
                "../a.yaml",
                "-f",
                "../local/values.yaml",
                "--set-file",
                "x.y=../rules.json"
            ]
        );
    }

    const OBJECTS: &str = r"
kind: Middleware
metadata: { name: oathkeeper-forward-auth }
spec: { forwardAuth: { address: http://ory-oathkeeper-api.platform.svc.cluster.local:4456/decisions } }
---
kind: Middleware
metadata: { name: strip }
spec: { stripPrefix: { prefixes: [/api] } }
---
kind: Middleware
metadata: { name: unused }
spec: { headers: {} }
---
kind: IngressRoute
metadata: { name: orders }
spec:
  routes:
    - match: Host(`h`) && (PathPrefix(`/api/orders`))
      middlewares: [{ name: oathkeeper-forward-auth, namespace: platform }, { name: strip }]
      services: [{ name: orders-server, port: 80 }]
---
kind: IngressRoute
metadata: { name: grafana }
spec:
  routes:
    - match: HostRegexp(`^grafana`)
      middlewares: [{ name: oathkeeper-forward-auth }]
      services: [{ name: grafana, port: 80 }]
";

    #[test]
    fn a_route_goes_to_its_local_port_and_an_ops_route_is_left_out() {
        let edge = edge(
            &objects(OBJECTS).unwrap(),
            &ports(),
            false,
            Path::new("c"),
            Path::new("k"),
        )
        .unwrap();
        let routers = edge["http"]["routers"].as_object().unwrap();
        assert_eq!(routers.keys().collect::<Vec<_>>(), ["orders-0"]);
        assert_eq!(
            routers["orders-0"]["middlewares"],
            json!(["oathkeeper-forward-auth", "strip"])
        );
        assert_eq!(
            edge["http"]["services"]["orders-server-8082"]["loadBalancer"]["servers"][0]["url"],
            "http://127.0.0.1:8082"
        );
        assert_eq!(
            edge["http"]["middlewares"]["oathkeeper-forward-auth"]["forwardAuth"]["address"],
            "http://127.0.0.1:4456/decisions"
        );
        assert!(edge["http"]["middlewares"].get("unused").is_none());
    }

    #[test]
    fn a_route_behind_a_gate_that_does_not_run_locally_is_left_out() {
        let text = format!(
            "{OBJECTS}---\nkind: Middleware\nmetadata: {{ name: design-gate }}\nspec: {{ forwardAuth: {{ address: http://oauth2-proxy.platform.svc.cluster.local/ }} }}\n---\nkind: IngressRoute\nmetadata: {{ name: preview }}\nspec: {{ routes: [{{ match: x, middlewares: [{{ name: design-gate }}], services: [{{ name: frontend-server }}] }}] }}\n"
        );
        let edge = edge(
            &objects(&text).unwrap(),
            &ports(),
            false,
            Path::new("c"),
            Path::new("k"),
        )
        .unwrap();
        assert!(edge["http"]["routers"].get("preview-0").is_none());
        assert!(edge["http"]["middlewares"].get("design-gate").is_none());
    }

    #[test]
    fn with_the_mock_a_gated_route_goes_to_the_mock() {
        let edge = edge(
            &objects(OBJECTS).unwrap(),
            &ports(),
            true,
            Path::new("c"),
            Path::new("k"),
        )
        .unwrap();
        assert_eq!(
            edge["http"]["routers"]["orders-0"]["service"],
            "orders-server-4010"
        );
        assert!(edge["http"]["routers"].get("grafana-0").is_none());
    }

    #[test]
    fn a_process_that_ended_without_success_or_was_skipped_has_failed() {
        let list = json!([
            { "name": "postgres", "status": "Completed", "exit_code": 1 },
            { "name": "kratos", "status": "Skipped", "exit_code": 1 },
            { "name": "databases", "status": "Completed", "exit_code": 0 },
            { "name": "mock", "status": "Disabled", "exit_code": 0 },
            { "name": "edge", "status": "Pending", "exit_code": 0 },
        ]);
        assert_eq!(failed(&list), ["postgres", "kratos"]);
    }

    #[test]
    fn a_native_version_that_differs_from_its_chart_is_reported() {
        let charts: BTreeMap<String, String> = [
            ("kratos", "v26.2.0"),
            ("oathkeeper", "v26.2.0"),
            ("traefik", "v3.7.19"),
        ]
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .into();
        assert_eq!(
            version_differences("kratos=26.2.0 oathkeeper=26.2.0 traefik=3.7.19", &charts),
            Vec::<String>::new()
        );
        let wrong = version_differences("kratos=26.2.0 oathkeeper=26.2.0 traefik=3.8.0", &charts);
        assert_eq!(wrong.len(), 1);
        assert!(wrong[0].starts_with("traefik"), "{wrong:?}");
    }

    #[test]
    fn a_route_that_names_an_undefined_middleware_is_an_error() {
        let text = "kind: IngressRoute\nmetadata: { name: r }\nspec: { routes: [{ match: x, middlewares: [{ name: nope }], services: [{ name: orders-server }] }] }\n";
        let err = edge(
            &objects(text).unwrap(),
            &ports(),
            false,
            Path::new("c"),
            Path::new("k"),
        )
        .unwrap_err();
        assert!(err.to_string().contains("nope"), "{err}");
    }

    #[test]
    fn the_common_password_host_gets_the_native_edge_port() {
        let text = "      config:\n        haveibeenpwned_host: dev.localtest.me/common-passwords\n        other: dev.localtest.me/x\n";
        let got = to_native_edge(text, "dev.localtest.me").unwrap();
        assert!(got.contains("haveibeenpwned_host: dev.localtest.me:8443/common-passwords"));
        assert!(got.contains("other: dev.localtest.me/x"));
    }

    /// A project on its own host, as one with `DOMAIN=acme.localtest.me` and local values that name it.
    const ACME: &str = "acme.localtest.me";

    #[test]
    fn a_non_default_domain_reaches_every_native_part() {
        // Kratos: the common-password host takes the native edge port on the host of DOMAIN.
        let kratos = "        haveibeenpwned_host: acme.localtest.me/common-passwords\n        cookies:\n          domain: acme.localtest.me\n        base_url: https://acme.localtest.me:8443/auth/\n";
        let kratos = to_native_edge(kratos, ACME).unwrap();
        assert!(kratos.contains("haveibeenpwned_host: acme.localtest.me:8443/common-passwords"));
        check_hosts("kratos.yaml", &kratos, ACME).unwrap();

        // The edge: a route on the host of DOMAIN keeps its rule, with and without the mock.
        let routes = OBJECTS.replace("Host(`h`)", "Host(`acme.localtest.me`)");
        for mock in [false, true] {
            let edge = edge(
                &objects(&routes).unwrap(),
                &ports(),
                mock,
                Path::new("c"),
                Path::new("k"),
            )
            .unwrap();
            assert_eq!(
                edge["http"]["routers"]["orders-0"]["rule"],
                "Host(`acme.localtest.me`) && (PathPrefix(`/api/orders`))"
            );
            check_hosts("edge.yaml", &edge.to_string(), ACME).unwrap();
        }

        // The certificate names the host of DOMAIN, its subdomains, and the ops tier.
        assert_eq!(
            certificate_names(ACME),
            [
                "acme.localtest.me",
                "*.acme.localtest.me",
                "*.ops.acme.localtest.me"
            ]
        );
    }

    #[test]
    fn a_rendered_file_on_another_host_than_domain_is_an_error() {
        let text = "base_url: https://dev.localtest.me:8443/auth/\nreturn: https://grafana.ops.acme.localtest.me/\n";
        let err = check_hosts("kratos.yaml", text, ACME)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("kratos.yaml names dev.localtest.me, and DOMAIN is acme.localtest.me"),
            "{err}"
        );
        // The default host leaves a line on another host alone.
        let kept = to_native_edge("haveibeenpwned_host: dev.localtest.me/x\n", ACME).unwrap();
        assert_eq!(kept, "haveibeenpwned_host: dev.localtest.me/x\n");
    }
}
