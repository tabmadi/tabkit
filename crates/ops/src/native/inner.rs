//! The native inner loop of a platform project, per its ADR-0600. The auth stack and the edge run as host processes,
//! on configuration rendered from the charts with the values files of the local ApplicationSets.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use regex::Regex;
use saphyr::{MarkedYaml, Scalar, YamlData};
use serde_json::{Map, Value, json};
use tabkit_core::yaml;

/// Where the rendered files and the state of the processes live, under the root of the project.
pub const DIR: &str = ".tabkit/native";
const PLATFORM_APPSET: &str = "infra/gitops/local-bootstrap/appset-platform.yaml";
const SERVICE_CHART: &str = "infra/helm/service";
const SERVICE_VALUES: &str = "infra/gitops/services/local";
const GATEWAY: &str = "infra/gateway";
const ORY_CHART: &str = "infra/helm/platform/ory";

/// The local port of each in-cluster address that the inner loop runs. A service's port comes from its registry.
const FIXED: &[(&str, u16)] = &[
    ("ory-kratos-public", 4433),
    ("ory-kratos-admin", 4434),
    ("ory-oathkeeper-api", 4456),
    ("ory-hydra-public", 4444),
    ("ory-hydra-admin", 4445),
    ("frontend-server", 3000),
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
/// With the mock, every route that has forward-auth goes to the mock, as the in-cluster mock took `/api`.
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
            let gated = names.iter().any(|m| m == "oathkeeper-forward-auth");
            let port = if mock && gated {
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

/// Renders the configuration of the inner loop into `DIR`, and returns the rendered file names.
pub fn render(mock: bool) -> Result<Vec<String>> {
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
        fs::write(dir.join(out), localise(body, &ports, &dir)?)?;
        written.push(out.to_string());
    }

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
    fs::write(
        dir.join("edge.yaml"),
        serde_json::to_string_pretty(&config)?,
    )?;
    written.push("edge.yaml".to_string());
    Ok(written)
}

/// `tabkit-ops native <verb>`.
pub fn run(args: &[String]) -> Result<()> {
    match args.first().map(String::as_str) {
        Some("render") => {
            let mock = args.iter().any(|a| a == "--mock");
            for file in render(mock)? {
                println!("{DIR}/{file}");
            }
            Ok(())
        }
        _ => bail!("usage: tabkit-ops native render [--mock]"),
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
    - match: PathPrefix(`/api/orders`)
      middlewares: [{ name: oathkeeper-forward-auth, namespace: platform }, { name: strip }]
      services: [{ name: orders-server, port: 80 }]
---
kind: IngressRoute
metadata: { name: grafana }
spec:
  routes:
    - match: HostRegexp(`^grafana`)
      middlewares: [{ name: strip }]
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
}
