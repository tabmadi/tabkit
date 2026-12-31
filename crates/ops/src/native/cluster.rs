//! The local cluster: its identity, its stages, and its verbs.

use std::fs;
use std::io::Write as _;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{Context, Result, bail};

use super::egress::Egress;
use super::{deploy, detail, exec, ok, step, warn};

pub const REGISTRY: &str = "registry.localhost";
/// How long `cluster up` waits for the local registry to answer.
const REGISTRY_WAIT_SECONDS: u64 = 180;
const KIND_CONFIG: &str = "infra/local/kind.yaml";
const MARKER: &str = "TABKIT_CLUSTER_ENV";
const PRELUDE: [&str; 9] = [
    "registry",
    "warm",
    "cluster",
    "cni",
    "coredns",
    "namespaces",
    "localca",
    "edge",
    "glue",
];
const STAGES: [&str; 7] = [
    "kyverno",
    "sopskey",
    "images",
    "argocd",
    "rootapp",
    "populatezot",
    "identities",
];

fn variable(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

pub fn sleep(seconds: u64) {
    std::thread::sleep(Duration::from_secs(seconds));
}

fn clusters() -> Vec<String> {
    exec::lossy("kind", &["get", "clusters"])
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

/// Starts this process again once with the proxy of the machine, so every child tool inherits it.
fn reexec_with_proxy() -> Result<()> {
    if variable(MARKER).is_some() {
        return Ok(());
    }
    let error = Command::new(std::env::current_exe()?)
        .args(std::env::args().skip(1))
        .envs(Egress::load().env())
        .env(MARKER, "1")
        .exec();
    bail!("cannot start again: {error}");
}

/// The cluster that a command acts on.
#[derive(Clone)]
pub struct Cluster {
    pub base: String,
    pub ns: String,
    pub domain: String,
    force: Vec<String>,
    up_started: String,
}

impl Cluster {
    /// The one local cluster, per ADR-0600 of the platform. `CLUSTER` names another one, such as a CI preview.
    pub fn local() -> Result<Self> {
        reexec_with_proxy()?;
        Ok(Self {
            base: variable("CLUSTER").unwrap_or_else(|| "platform".to_string()),
            ns: variable("NS").unwrap_or_else(|| "platform".to_string()),
            domain: super::domain(),
            force: variable("FORCE").map_or_default(|f| f.split(',').map(str::to_string).collect()),
            up_started: exec::output("date", &["-u", "+%Y-%m-%dT%H:%M:%SZ"])?
                .trim()
                .to_string(),
        })
    }

    pub fn name(&self) -> String {
        self.base.clone()
    }

    pub fn ctx(&self) -> String {
        format!("kind-{}", self.name())
    }

    pub fn up_hint(&self) -> &'static str {
        "just cluster-up"
    }

    fn forced(&self, stage: &str) -> bool {
        self.force.iter().any(|f| f == stage)
    }

    /// kubectl with its output on the terminal.
    pub fn k(&self, args: &[&str]) -> Result<()> {
        let ctx = self.ctx();
        exec::status("kubectl", &with_context(&ctx, args), &[])
    }

    /// kubectl with its standard output dropped.
    pub fn kq(&self, args: &[&str]) -> Result<()> {
        self.kout(args).map(|_| ())
    }

    pub fn kout(&self, args: &[&str]) -> Result<String> {
        let ctx = self.ctx();
        exec::output("kubectl", &with_context(&ctx, args))
    }

    /// kubectl output whatever its exit code, for a read that is a diagnostic.
    pub fn klossy(&self, args: &[&str]) -> Option<String> {
        let ctx = self.ctx();
        exec::lossy("kubectl", &with_context(&ctx, args))
    }

    pub fn kok(&self, args: &[&str]) -> bool {
        let ctx = self.ctx();
        exec::succeeds("kubectl", &with_context(&ctx, args))
    }

    /// `kubectl apply -f -` with this manifest.
    pub fn apply(&self, namespace: Option<&str>, manifest: &str) -> Result<()> {
        let ctx = self.ctx();
        let mut args = vec!["--context", ctx.as_str()];
        if let Some(namespace) = namespace {
            args.extend(["-n", namespace]);
        }
        args.extend(["apply", "-f", "-"]);
        pipe_in("kubectl", &args, manifest)
    }

    /// helm with its output on the terminal.
    pub fn h(&self, args: &[&str]) -> Result<()> {
        let ctx = self.ctx();
        let mut all = vec!["--kube-context", ctx.as_str()];
        all.extend(args);
        exec::status("helm", &all, &[])
    }

    /// `helm upgrade --install` of one release. When it fails, the log shows what its namespace holds before the error.
    fn install(&self, release: &str, namespace: &str, args: &[&str]) -> Result<()> {
        let mut all = vec!["upgrade", "--install", release];
        all.extend(args);
        all.extend(["-n", namespace]);
        self.h(&all).inspect_err(|_| {
            super::cluster_diag::after_failed_install(self, release, namespace);
        })
    }

    fn hok(&self, args: &[&str]) -> bool {
        let ctx = self.ctx();
        let mut all = vec!["--kube-context", ctx.as_str()];
        all.extend(args);
        exec::succeeds("helm", &all)
    }

    fn hout(&self, args: &[&str]) -> Result<String> {
        let ctx = self.ctx();
        let mut all = vec!["--kube-context", ctx.as_str()];
        all.extend(args);
        exec::output("helm", &all)
    }

    pub fn exists(&self, name: &str) -> bool {
        clusters().iter().any(|c| c == name)
    }

    pub fn require(&self) -> Result<()> {
        require_tools(&["kubectl"])?;
        if !self.kok(&["cluster-info"]) {
            bail!(
                "cluster {} is not reachable. Run '{}' first",
                self.ctx(),
                self.up_hint()
            );
        }
        Ok(())
    }

    /// The Argo application of a service. The ApplicationSet names it with or without the file extension.
    pub fn argo_service_app(&self, service: &str) -> Option<String> {
        [
            format!("local-service-{service}"),
            format!("local-service-{service}.yaml"),
        ]
        .into_iter()
        .find(|name| self.kok(&["-n", "argocd", "get", "application.argoproj.io", name]))
    }

    /// A node under disk or memory pressure evicts pods, so nothing converges until the pressure ends.
    pub fn fail_on_pressure(&self) -> Result<()> {
        let conditions = r#"jsonpath={range .items[*]}{.metadata.name}{range .status.conditions[?(@.status=="True")]} {.type}{end}{"\n"}{end}"#;
        let Ok(text) = self.kout(&["get", "nodes", "-o", conditions]) else {
            return Ok(());
        };
        if let Some(reason) = pressured(&text) {
            bail!(
                "{reason}, so kubelet evicts pods and the cluster cannot converge. Free the host first: `docker system df` shows what Docker holds, and `nix-store --gc` frees the Nix store"
            );
        }
        Ok(())
    }

    pub fn wait_for(&self, what: &str, budget: u64, mut probe: impl FnMut() -> bool) -> Result<()> {
        let mut waited = 0;
        while !probe() {
            if waited >= budget {
                bail!("timed out after {budget}s waiting for {what}");
            }
            sleep(2);
            waited += 2;
        }
        Ok(())
    }

    fn run_stage(&self, stage: &str) -> Result<()> {
        match stage {
            "registry" => self.stage_registry(),
            "warm" => Self::stage_warm(),
            "cluster" => self.stage_cluster(),
            "cni" => self.stage_cni(),
            "coredns" => self.stage_coredns(),
            "namespaces" => self.stage_namespaces(),
            "localca" => self.stage_localca(),
            "edge" => self.stage_edge(),
            "glue" => self.stage_glue(None),
            "identities" => exec::status("bash", &["scripts/identity-seed.sh"], &[]),
            "kyverno" => self.stage_kyverno(),
            "sopskey" => self.stage_sopskey(),
            "images" => super::cluster_images::stage(self),
            "argocd" => self.stage_argocd(),
            "rootapp" => super::cluster_argo::stage_rootapp(self, &self.up_started),
            "populatezot" => {
                self.stage_populate();
                Ok(())
            }
            other => bail!("no stage {other}"),
        }
    }

    fn ci_job() -> String {
        let part = |name: &str| std::env::var(name).unwrap_or_default();
        format!(
            "{}-{}-{}",
            part("GITHUB_RUN_ID"),
            part("GITHUB_JOB"),
            part("GITHUB_RUN_ATTEMPT")
        )
    }

    fn registry_job() -> String {
        exec::lossy(
            "docker",
            &[
                "inspect",
                "-f",
                r#"{{index .Config.Labels "platform.ci-job"}}"#,
                REGISTRY,
            ],
        )
        .unwrap_or_default()
        .trim()
        .to_string()
    }

    fn ci_owned(name: &str) -> bool {
        if variable("CI").is_none() {
            return true;
        }
        variable("RUNNER_TEMP")
            .and_then(|dir| fs::read_to_string(Path::new(&dir).join("kind-cluster")).ok())
            .is_some_and(|text| text.lines().any(|l| l == name))
    }

    /// A CI job waits for another job on the same runner, and never moves its registry or cluster.
    fn ci_wait_for_runner(&self) -> Result<()> {
        let mut waited = 0;
        loop {
            let held = Self::registry_job();
            let other_job = !held.is_empty() && held != Self::ci_job();
            if !other_job && !self.exists(&self.name()) {
                return Ok(());
            }
            if waited >= 3600 {
                bail!("another job has held this runner's registry and edge for an hour");
            }
            if waited == 0 {
                step("waiting for another job to release this runner's registry and edge");
            }
            sleep(30);
            waited += 30;
        }
    }

    fn stage_registry(&self) -> Result<()> {
        if variable("CI").is_some() {
            self.ci_wait_for_runner()?;
        }
        let runtime = variable("XDG_RUNTIME_DIR").unwrap_or_else(|| "/tmp".to_string());
        let creds = format!("{runtime}/zot-sync-creds-{REGISTRY}.json");
        if Path::new(&creds).is_dir() {
            fs::remove_dir_all(&creds)?;
        }
        let body = if let (Some(user), Some(token)) =
            (variable("DOCKERHUB_USERNAME"), variable("DOCKERHUB_TOKEN"))
        {
            detail(&format!("docker hub sync authenticated as {user}"));
            serde_json::json!({ "registry-1.docker.io": { "username": user, "password": token } })
                .to_string()
        } else {
            detail(
                "docker hub sync is anonymous. The pull limit for each IP applies, and this runner shares its IP",
            );
            "{}".to_string()
        };
        fs::write(&creds, format!("{body}\n"))?;
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&creds, fs::Permissions::from_mode(0o600))?;

        let root = std::env::current_dir()?;
        let cache = variable("XDG_CACHE_HOME")
            .unwrap_or_else(|| format!("{}/.cache", std::env::var("HOME").unwrap_or_default()));
        let data = variable("ZOT_DATA").unwrap_or_else(|| format!("{cache}/zot/{REGISTRY}"));
        let source = format!("{}/infra/local/zot-config.yaml", root.display());
        let mirror = Egress::load().mirror;
        // On a site with a mirror, every upstream comes from it, and zot reads a JSON copy of the config that says so.
        let (config, inside) = if let Some(mirror) = &mirror {
            let refs = fs::read_to_string("infra/local/image-refs.txt").unwrap_or_default();
            let text = mirrored_zot_config(&fs::read_to_string(&source)?, &refs, mirror)?;
            let path = format!("{runtime}/zot-config-{REGISTRY}.json");
            fs::write(&path, text)?;
            (path, "/etc/zot/config.json")
        } else if strict() {
            // Strict mode syncs only the repositories of the image list, so an unlisted image fails as on a closed site.
            let refs = fs::read_to_string("infra/local/image-refs.txt").unwrap_or_default();
            let text = strict_zot_config(&fs::read_to_string(&source)?, &refs)?;
            let path = format!("{runtime}/zot-config-{REGISTRY}.json");
            fs::write(&path, text)?;
            detail("strict mode: zot syncs only the repositories of infra/local/image-refs.txt");
            (path, "/etc/zot/config.json")
        } else {
            (source, "/etc/zot/config.yaml")
        };
        let mut want = vec![
            format!("{config}:{inside}"),
            format!("{creds}:/etc/zot/sync-creds.json"),
            format!("{data}:/var/lib/zot"),
        ];
        want.sort();
        if exec::succeeds("docker", &["inspect", REGISTRY]) {
            let raw = exec::output(
                "docker",
                &[
                    "inspect",
                    "-f",
                    "{{range .Mounts}}{{.Source}}:{{.Destination}}{{\"\\n\"}}{{end}}",
                    REGISTRY,
                ],
            )?;
            let mut have: Vec<String> = raw
                .lines()
                .filter(|l| !l.is_empty())
                .map(str::to_string)
                .collect();
            have.sort();
            if have != want {
                step(&format!("recreating '{REGISTRY}' against this checkout"));
                exec::output("docker", &["rm", "-f", REGISTRY])?;
            }
        }
        if exec::succeeds("docker", &["inspect", REGISTRY]) {
            if exec::output("docker", &["inspect", "-f", "{{.State.Running}}", REGISTRY])?.trim()
                != "true"
            {
                step(&format!("starting the local registry '{REGISTRY}'"));
                exec::output("docker", &["start", REGISTRY])?;
            }
        } else {
            step(&format!(
                "creating the local registry '{REGISTRY}:5000', which is zot"
            ));
            fs::create_dir_all(&data)?;
            let user = format!(
                "{}:{}",
                exec::output("id", &["-u"])?.trim(),
                exec::output("id", &["-g"])?.trim()
            );
            let label = format!("platform.ci-job={}", Self::ci_job());
            let (config_mount, creds_mount, data_mount) = (
                format!("{config}:{inside}:ro"),
                format!("{creds}:/etc/zot/sync-creds.json:ro"),
                format!("{data}:/var/lib/zot"),
            );
            let image = crate::zot_image().context("the shell library names no registry image")?;
            let image = mirror
                .as_ref()
                .map_or(image.clone(), |m| format!("{m}/{image}"));
            let mut args = vec!["run", "-d", "--restart=always", "--name", REGISTRY];
            if variable("CI").is_some() {
                args.extend(["--label", &label]);
            }
            args.extend([
                "-p",
                "127.0.0.1:5000:5000",
                "--user",
                &user,
                "-v",
                &config_mount,
                "-v",
                &creds_mount,
                "-v",
                &data_mount,
                &image,
                "serve",
                inside,
            ]);
            exec::output("docker", &args)?;
        }
        // zot reads its whole store at start to build the search index of its console. A large store on a loaded runner
        // takes longer than a minute, so the wait is long. It ends early when zot exits.
        let mut last = String::new();
        let deadline = std::time::Instant::now() + Duration::from_secs(REGISTRY_WAIT_SECONDS);
        while std::time::Instant::now() < deadline {
            let probe = Command::new("curl")
                .args([
                    "-sS",
                    "-o",
                    "/dev/null",
                    "-w",
                    "%{http_code}",
                    "--noproxy",
                    "*",
                    "--max-time",
                    "5",
                    "http://127.0.0.1:5000/v2/",
                ])
                .stdin(Stdio::null())
                .output()
                .context("cannot run curl")?;
            let code = String::from_utf8_lossy(&probe.stdout).trim().to_string();
            if code == "200" {
                return Ok(());
            }
            last =
                super::cluster_diag::probe_result(&code, &String::from_utf8_lossy(&probe.stderr));
            let state = exec::lossy("docker", &["inspect", "-f", "{{.State.Status}}", REGISTRY])
                .unwrap_or_default();
            if state.trim() != "running" && state.trim() != "restarting" {
                break;
            }
            sleep(1);
        }
        super::cluster_diag::registry_not_serving(REGISTRY, &last);
        bail!("the registry '{REGISTRY}' is not serving on :5000. The last probe: {last}")
    }

    fn stage_warm() -> Result<()> {
        const REFS: &str = "infra/local/image-refs.txt";
        let text = fs::read_to_string(REFS)
            .with_context(|| format!("{REFS} is missing. Run 'just gen-image-allowlist'"))?;
        let wanted = warm_list(&text);
        if wanted.is_empty() {
            bail!("{REFS} names no local image. Run 'just gen-image-allowlist'");
        }
        step(&format!(
            "warming the registry with {} third-party image(s)",
            wanted.len()
        ));
        let (mut warmed, mut fetched, mut missed, mut missed_paths) =
            (0, 0, Vec::new(), Vec::new());
        for reference in &wanted {
            let image = ImageRef::parse(reference);
            if image.cached() {
                warmed += 1;
                continue;
            }
            detail(&format!("· {reference}"));
            let status = image.fetch();
            if status == "200" {
                fetched += 1;
            } else {
                missed.push(format!("{reference}, HTTP {status}"));
                missed_paths.push(image.path.clone());
            }
        }
        ok(&format!(
            "registry warm: {warmed} already cached, {fetched} fetched"
        ));
        if missed.is_empty() {
            return Ok(());
        }
        for line in &missed {
            eprintln!("    · {line}");
        }
        report_missed(&missed_paths);
        bail!(
            "{} image(s) above could not be cached. The nodes pull only from\n  this registry, so the cluster cannot start without them. Run it again to retry.\n  If it still fails, check egress with 'just egress-setup --check'.",
            missed.len()
        );
    }

    fn stage_cluster(&self) -> Result<()> {
        let name = self.name();
        if self.exists(&name) {
            let nodes = exec::output("kind", &["get", "nodes", "--name", &name])?;
            let nodes: Vec<&str> = nodes.lines().collect();
            let stopped = nodes.iter().any(|n| {
                exec::lossy("docker", &["inspect", "-f", "{{.State.Running}}", n])
                    .is_some_and(|o| o.trim() == "false")
            });
            if stopped {
                step(&format!(
                    "starting {} stopped node(s) of '{name}'",
                    nodes.len()
                ));
                for node in &nodes {
                    exec::output("docker", &["start", node])?;
                }
                // During a cold start, the API server can answer Forbidden until its RBAC is loaded.
                self.wait_for("the API server", 180, || self.kok(&["get", "nodes"]))?;
                self.k(&[
                    "wait",
                    "--for=condition=Ready",
                    "node",
                    "--all",
                    "--timeout=300s",
                ])?;
            }
        } else {
            step(&format!(
                "creating kind cluster '{name}' from {KIND_CONFIG}"
            ));
            let mut args = vec![
                "create",
                "cluster",
                "--name",
                &name,
                "--config",
                KIND_CONFIG,
            ];
            // The node image of kind.yaml, through the mirror. A closed site has no Docker Hub to pull it from.
            let node = match (
                Egress::load().mirror,
                kind_node_image(&fs::read_to_string(KIND_CONFIG)?),
            ) {
                (Some(mirror), Some(image)) => {
                    Some(format!("{mirror}/{}", super::egress::full_name(&image)))
                }
                _ => None,
            };
            if let Some(node) = &node {
                args.extend(["--image", node]);
            }
            exec::status("kind", &args, &[])?;
            if let (Some(_), Some(dir)) = (variable("CI"), variable("RUNNER_TEMP")) {
                fs::write(Path::new(&dir).join("kind-cluster"), format!("{name}\n"))?;
            }
        }
        if exec::succeeds("docker", &["network", "inspect", "kind"]) {
            let networks = exec::output(
                "docker",
                &[
                    "inspect",
                    REGISTRY,
                    "--format",
                    "{{range $k, $v := .NetworkSettings.Networks}}{{$k}} {{end}}",
                ],
            )?;
            if !networks.split_whitespace().any(|n| n == "kind") {
                step(&format!("attaching {REGISTRY} to the kind network"));
                exec::output("docker", &["network", "connect", "kind", REGISTRY])?;
            }
        }
        exec::output("kubectl", &["config", "use-context", &self.ctx()])?;
        Ok(())
    }

    fn stage_cni(&self) -> Result<()> {
        let ready = self
            .kout(&[
                "get",
                "node",
                "-o",
                r#"jsonpath={.items[0].status.conditions[?(@.type=="Ready")].status}"#,
            ])
            .unwrap_or_default();
        if !self.forced("cni")
            && self.hok(&["-n", "kube-system", "status", "cilium"])
            && ready.contains("True")
        {
            return Ok(());
        }
        let apiserver = format!("{}-control-plane", self.name());
        step(&format!(
            "installing Cilium with apiserver {apiserver}:6443"
        ));
        chart_deps("infra/helm/platform/cilium")?;
        let host = format!("cilium.k8sServiceHost={apiserver}");
        self.install(
            "cilium",
            "kube-system",
            &[
                "infra/helm/platform/cilium",
                "--set",
                "cilium.operator.replicas=1",
                "--set",
                &host,
                "--set",
                "cilium.k8sServicePort=6443",
                "--timeout",
                "5m",
            ],
        )?;
        self.k(&[
            "wait",
            "--for=condition=Ready",
            "node",
            "--all",
            "--timeout=600s",
        ])?;
        self.kq(&[
            "-n",
            "kube-system",
            "patch",
            "svc",
            "hubble-peer",
            "--type",
            "merge",
            "-p",
            r#"{"spec":{"publishNotReadyAddresses":true}}"#,
        ])?;
        ok("Cilium installed, node Ready");
        Ok(())
    }

    fn stage_coredns(&self) -> Result<()> {
        let corefile = self.kout(&[
            "-n",
            "kube-system",
            "get",
            "configmap",
            "coredns",
            "-o",
            "jsonpath={.data.Corefile}",
        ])?;
        if !self.forced("coredns") && corefile.contains(&format!("name exact {}", self.domain)) {
            return Ok(());
        }
        step(&format!("rewriting {} to the edge in CoreDNS", self.domain));
        let patched = patch_corefile(&corefile, &self.domain);
        let literal = format!("Corefile={patched}");
        let manifest = self.kout(&[
            "-n",
            "kube-system",
            "create",
            "configmap",
            "coredns",
            &format!("--from-literal={literal}"),
            "--dry-run=client",
            "-o",
            "yaml",
        ])?;
        self.apply(None, &manifest)?;
        self.kq(&["-n", "kube-system", "rollout", "restart", "deploy/coredns"])?;
        self.k(&[
            "-n",
            "kube-system",
            "rollout",
            "status",
            "deploy/coredns",
            "--timeout=180s",
        ])
    }

    fn stage_namespaces(&self) -> Result<()> {
        step("applying the namespaces and their pod-security profile");
        let manifest = self.hout(&[
            "template",
            "namespaces",
            "infra/helm/platform/namespaces",
            "-f",
            "infra/gitops/platform/local/values.yaml",
        ])?;
        self.apply(None, &manifest)
    }

    fn stage_edge(&self) -> Result<()> {
        // A chart bump in git changes the appVersion, so a cluster that runs another one upgrades.
        let wanted = fs::read_to_string("infra/helm/platform/traefik/Chart.yaml")
            .ok()
            .and_then(|text| app_version(&text));
        let running = self
            .hout(&[
                "-n",
                "kube-system",
                "list",
                "--filter",
                "^traefik$",
                "-o",
                "json",
            ])
            .ok()
            .and_then(|json| released_app_version(&json));
        if !self.forced("edge")
            && wanted.is_some()
            && wanted == running
            && self.kok(&[
                "-n",
                "kube-system",
                "rollout",
                "status",
                "ds/traefik",
                "--timeout=0",
            ])
        {
            return Ok(());
        }
        step("installing Traefik, the edge controller");
        chart_deps("infra/helm/platform/traefik")?;
        self.install(
            "traefik",
            "kube-system",
            &["infra/helm/platform/traefik", "--timeout", "5m"],
        )?;
        self.k(&[
            "-n",
            "kube-system",
            "rollout",
            "status",
            "ds/traefik",
            "--timeout=300s",
        ])
    }

    /// Points the edge at a process on the host. Without a target, it applies the shared glue for the frontend.
    /// The machine's mkcert CA as the Secret that cert-manager's `local-ca` issuer signs with, per ADR-0600 of the platform.
    fn stage_localca(&self) -> Result<()> {
        let (cert, key) = super::inner::local_ca()?;
        let secret = exec::output(
            "kubectl",
            &[
                "create",
                "secret",
                "tls",
                "local-ca-tls",
                "-n",
                &self.ns,
                "--cert",
                &cert.display().to_string(),
                "--key",
                &key.display().to_string(),
                "--dry-run=client",
                "-o",
                "yaml",
            ],
        )?;
        self.apply(None, &secret)?;
        ok("local CA loaded from mkcert");
        Ok(())
    }

    pub fn stage_glue(&self, target: Option<(&str, &str)>) -> Result<()> {
        if !self.kok(&["get", "crd", "ingressroutes.traefik.io"]) {
            bail!("traefik.io CRDs are not registered. Start the cluster first");
        }
        let (name, port) = target.unwrap_or(("frontend", "3000"));
        let node = format!("{}-control-plane", self.name());
        let gateway = exec::output(
            "docker",
            &[
                "inspect",
                &node,
                "--format",
                "{{range .NetworkSettings.Networks}}{{.Gateway}}{{end}}",
            ],
        )?
        .trim()
        .to_string();
        if gateway.is_empty() {
            bail!("could not read the docker-bridge gateway for {node}");
        }
        if target.is_none() {
            self.kq(&["apply", "-f", "infra/local/edge-auth.yaml"])?;
        }
        self.apply(None, &endpoint_slice(name, &self.ns, port, &gateway))?;
        ok(&format!(
            "edge glue applied: {name} → host {gateway}:{port}"
        ));
        Ok(())
    }

    fn stage_sopskey(&self) -> Result<()> {
        step("planting sops-age-key, the local throwaway key");
        let manifest = self.kout(&[
            "-n",
            &self.ns,
            "create",
            "secret",
            "generic",
            "sops-age-key",
            "--from-file=keys.txt=infra/gitops/platform/local/age.key",
            "--dry-run=client",
            "-o",
            "yaml",
        ])?;
        self.apply(None, &manifest)
    }

    fn stage_kyverno(&self) -> Result<()> {
        if !self.kok(&[
            "-n",
            "kyverno",
            "get",
            "deploy",
            "kyverno-admission-controller",
        ]) {
            return Ok(());
        }
        step("waiting for the Kyverno admission webhook to serve");
        self.k(&[
            "-n",
            "kyverno",
            "rollout",
            "status",
            "deploy/kyverno-admission-controller",
            "--timeout=300s",
        ])?;
        self.wait_for("a ready kyverno endpoint", 120, || {
            self.kout(&[
                "-n",
                "kyverno",
                "get",
                "endpointslice",
                "-l",
                "kubernetes.io/service-name=kyverno-svc",
                "-o",
                "jsonpath={.items[*].endpoints[?(@.conditions.ready==true)].addresses[0]}",
            ])
            .is_ok_and(|o| !o.trim().is_empty())
        })
    }

    fn stage_argocd(&self) -> Result<()> {
        step("installing ArgoCD");
        const CHART: &str = "infra/helm/platform/argocd";
        chart_deps(CHART)?;
        let mut args = vec![CHART, "--create-namespace", "--timeout", "8m"];
        let proxy_values =
            std::env::temp_dir().join(format!("tabkit-argocd-egress-{}.yaml", std::process::id()));
        if let Some(values) = Egress::load().argocd_values() {
            fs::write(&proxy_values, values)?;
            args.extend([
                "-f",
                proxy_values.to_str().context("temp path is not UTF-8")?,
            ]);
        }
        self.install("argocd", "argocd", &args)?;
        for deployment in [
            "argocd-server",
            "argocd-repo-server",
            "argocd-applicationset-controller",
        ] {
            self.k(&[
                "-n",
                "argocd",
                "rollout",
                "status",
                &format!("deploy/{deployment}"),
                "--timeout=300s",
            ])?;
        }
        super::cluster_argo::stage_repo_creds(self)
    }

    fn stage_populate(&self) {
        if variable("CI").is_some() {
            detail(
                "populate-zot: skipped in CI. Run `just cluster-populate-zot` to fill the zot.ops catalogue",
            );
            return;
        }
        if deploy::populate_zot(self).is_err() {
            warn(
                "populate-zot did not complete. The in-cluster zot console can be empty. This is not fatal",
            );
        }
    }

    fn epilogue(&self) {
        let (domain, login) = (&self.domain, login_hint());
        println!(
            "\n✓ cluster-up: Argo CD deploys from master.\n  Product:      https://{domain}:8443/api/<resource>/\n  Log in:       https://{domain}:8443/auth/login as {login}\n  Ops tier:     https://<name>.ops.{domain}:8443/ for argocd, grafana, hubble,\n                temporal, seaweedfs, admin, headlamp, and pgweb, per ADR-0304\n  Frontend:     the chart, or `just dev-frontend` on :3000.\n  Diagnose:     just cluster-status\n  Break-glass:  just ops-forward <ui> with your kubeconfig, see docs/guide/break-glass.md\n  Teardown:     just cluster-stop to keep the cache, or cluster-down to delete"
        );
    }

    pub fn up(&self) -> Result<()> {
        step(&format!("bringing up the cluster '{}'", self.name()));
        preflight_disk()?;
        for stage in PRELUDE.iter().chain(&STAGES) {
            self.run_stage(stage)?;
            self.fail_on_pressure()?;
        }
        if !strict() && Egress::load().mirror.is_none() {
            warn_unlisted();
        }
        self.epilogue();
        Ok(())
    }

    fn stop(&self) -> Result<()> {
        let name = self.name();
        if !self.exists(&name) {
            ok(&format!("cluster '{name}' does not exist. Nothing to stop"));
            return Ok(());
        }
        let nodes = exec::output("kind", &["get", "nodes", "--name", &name])?;
        let nodes: Vec<&str> = nodes.lines().collect();
        step(&format!(
            "stopping '{name}': {} node(s), image cache kept",
            nodes.len()
        ));
        let mut args = vec!["stop"];
        args.extend(&nodes);
        exec::output("docker", &args)?;
        ok(&format!("stopped. Resume with '{}'", self.up_hint()));
        Ok(())
    }

    pub fn down(&self) -> Result<()> {
        let name = self.name();
        if variable("CI").is_some() && Self::registry_job() == Self::ci_job() {
            exec::output("docker", &["rm", "-f", REGISTRY])?;
        }
        if !self.exists(&name) {
            ok(&format!(
                "cluster '{name}' does not exist. Nothing to delete"
            ));
            return Ok(());
        }
        if !Self::ci_owned(&name) {
            ok(&format!(
                "cluster '{name}' belongs to another job on this runner. Left alone"
            ));
            return Ok(());
        }
        step(&format!("deleting kind cluster '{name}'"));
        exec::status("kind", &["delete", "cluster", "--name", &name], &[])?;
        ok(&format!(
            "deleted '{name}'. The registry container stays, because it is host-level"
        ));
        Ok(())
    }

    fn heal(&self) -> Result<()> {
        let name = self.name();
        if !exec::succeeds("docker", &["inspect", &format!("{name}-control-plane")]) {
            bail!("cluster '{name}' does not exist. Nothing to heal");
        }
        step(&format!("restarting the nodes of '{name}'"));
        let nodes = exec::output("kind", &["get", "nodes", "--name", &name])?;
        let mut args = vec!["restart"];
        args.extend(nodes.lines());
        exec::output("docker", &args)?;
        self.wait_for("the API server", 180, || {
            self.kok(&["get", "--raw", "/healthz"])
        })?;
        self.k(&[
            "wait",
            "--for=condition=Ready",
            "node",
            "--all",
            "--timeout=300s",
        ])?;
        self.kq(&["-n", "kube-system", "rollout", "restart", "ds/cilium"])?;
        self.k(&[
            "-n",
            "kube-system",
            "rollout",
            "status",
            "ds/cilium",
            "--timeout=180s",
        ])?;
        self.kq(&["-n", "kube-system", "rollout", "restart", "deploy/coredns"])?;
        if self
            .k(&[
                "-n",
                "kube-system",
                "rollout",
                "status",
                "deploy/coredns",
                "--timeout=180s",
            ])
            .is_err()
        {
            bail!(
                "CoreDNS is still not Ready. The Cilium datapath has a fault that a\n  restart does not clear. Recreate the cluster: just cluster-down && {}",
                self.up_hint()
            );
        }
        self.run_stage("glue")?;
        ok("heal complete. Pods can reach the API again");
        Ok(())
    }

    fn status(&self) -> Result<()> {
        let name = self.name();
        step(&format!("cluster '{name}', context {}", self.ctx()));
        if !self.exists(&name) {
            warn(&format!("not created. Run '{}'", self.up_hint()));
            return Ok(());
        }
        let state = exec::output("docker", &["inspect", "-f", "{{.State.Status}}", REGISTRY])
            .map_or_else(|_| "absent".to_string(), |o| o.trim().to_string());
        detail(&format!("registry {REGISTRY}:5000: {state}"));
        self.k(&["get", "nodes"])?;
        // The namespaces chart creates `argocd`, so only the CRD shows that Argo CD runs.
        if self.kok(&["get", "crd", "applications.argoproj.io"]) {
            self.k(&["-n", "argocd", "get", "applications.argoproj.io", "-o", "custom-columns=APP:.metadata.name,SYNC:.status.sync.status,HEALTH:.status.health.status"])?;
        } else {
            self.h(&["-n", &self.ns, "list", "--short"])?;
        }
        let pods = self
            .kout(&[
                "get",
                "pods",
                "-A",
                "--field-selector=status.phase!=Running,status.phase!=Succeeded",
            ])
            .unwrap_or_default();
        if pods.trim().is_empty() {
            ok("every pod is Running or Succeeded");
        } else {
            print!("{pods}");
        }
        Ok(())
    }

    fn classify(name: &str) -> Result<&'static str> {
        let mut kinds = Vec::new();
        if Path::new(&format!("services/{name}")).is_dir() && !name.starts_with('_') {
            kinds.push("service");
        }
        if Path::new(&format!("apps/{name}")).is_dir()
            && Path::new(&format!("infra/gitops/services/local/values/{name}.yaml")).is_file()
        {
            kinds.push("app");
        }
        if Path::new(&format!("infra/helm/platform/{name}")).is_dir() {
            kinds.push("chart");
        }
        match kinds.as_slice() {
            [one] => Ok(one),
            [] => {
                detail(&format!(
                    "services:        {}",
                    child_dirs("services")
                        .iter()
                        .filter(|n| !n.starts_with('_'))
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(" ")
                ));
                detail(&format!(
                    "platform charts: {}",
                    child_dirs("infra/helm/platform").join(" ")
                ));
                bail!("'{name}' is not a service, an app, or a platform chart");
            }
            many => bail!(
                "'{name}' is a {} at the same time. Rename one, because the namespaces must stay disjoint",
                many.join(" ")
            ),
        }
    }

    fn remove(&self, name: &str) -> Result<()> {
        self.require()?;
        let kind = Self::classify(name)?;
        let selector = format!("local.platform/glue={name}");
        if kind == "service" {
            let listed = self
                .kout(&[
                    "-n",
                    &self.ns,
                    "get",
                    "service,ingressroute,middleware,endpointslice",
                    "-l",
                    &selector,
                    "-o",
                    "name",
                ])
                .unwrap_or_default();
            if !listed.trim().is_empty() {
                step(&format!("removing the native edge glue for {name}"));
                self.kq(&[
                    "-n",
                    &self.ns,
                    "delete",
                    "service,ingressroute,middleware,endpointslice",
                    "-l",
                    &selector,
                    "--ignore-not-found",
                ])?;
            }
            let pidfile = deploy::run_dir().join(format!("portforward-{name}.pid"));
            if pidfile.is_file() {
                step(&format!("stopping the {name} port-forward"));
                let pid = fs::read_to_string(&pidfile)?;
                let _ = exec::succeeds("kill", &[pid.trim()]);
                fs::remove_file(&pidfile)?;
            }
        }
        let app = if kind == "chart" {
            Some(format!("local-platform-{name}"))
        } else {
            self.argo_service_app(name)
        };
        let owned = app
            .as_ref()
            .filter(|a| self.kok(&["-n", "argocd", "get", "application.argoproj.io", a]));
        if owned.is_some() {
            step(&format!("handing {name} back to ArgoCD"));
            self.kq(&[
                "-n",
                &self.ns,
                "delete",
                "secret",
                "-l",
                &format!("owner=helm,name={name}"),
                "--ignore-not-found",
            ])?;
        } else if self.hok(&["-n", &self.ns, "status", name]) {
            step(&format!("uninstalling {name}"));
            self.h(&["-n", &self.ns, "uninstall", name])?;
        } else {
            detail(&format!(
                "no helm release '{name}' in {}. Nothing to uninstall",
                self.ns
            ));
        }
        if let Some(app) = owned {
            step(&format!("restoring ArgoCD auto-sync on {app}"));
            self.kq(&[
                "-n",
                "argocd",
                "patch",
                "application.argoproj.io",
                app,
                "--type",
                "merge",
                "-p",
                r#"{"spec":{"syncPolicy":{"automated":{"prune":true,"selfHeal":true}}}}"#,
            ])?;
            detail(&format!("Argo syncs {name} again from committed master"));
        }
        ok(&format!("{name} removed"));
        Ok(())
    }
}

fn with_context<'a>(ctx: &'a str, args: &[&'a str]) -> Vec<&'a str> {
    let mut all = vec!["--context", ctx];
    all.extend(args);
    all
}

fn login_hint() -> String {
    let root = std::env::current_dir().unwrap_or_default();
    let code = format!(
        "const {{ADMIN}} = await import('{}/test/e2e/fixtures/identities.ts'); console.log(ADMIN.email + ' with password ' + ADMIN.password)",
        root.display()
    );
    exec::output("bun", &["--silent", "-e", &code]).map_or_else(
        |_| "the admin in test/e2e/fixtures/identities.ts".to_string(),
        |o| o.trim().to_string(),
    )
}

fn child_dirs(root: &str) -> Vec<String> {
    let mut out: Vec<String> = fs::read_dir(root).map_or_default(|entries| {
        entries
            .filter_map(Result::ok)
            .filter(|e| e.path().is_dir())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect()
    });
    out.sort();
    out
}

pub fn require_tools(tools: &[&str]) -> Result<()> {
    for tool in tools {
        let found = std::env::var_os("PATH")
            .is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join(tool).is_file()));
        if !found {
            bail!(
                "{tool} not found on PATH. Run this through just, inside the dev shell of flake.nix, which puts the pinned toolchain there"
            );
        }
    }
    Ok(())
}

/// True when `helm dependency list` reports each dependency as `ok`: its archive in `charts/` matches the lock.
fn deps_vendored(listing: &str) -> bool {
    let rows: Vec<&str> = listing
        .lines()
        .skip(1)
        .filter(|line| !line.trim().is_empty())
        .collect();
    !rows.is_empty()
        && rows
            .iter()
            .all(|row| row.split_whitespace().last() == Some("ok"))
}

/// The dependencies of a chart. A vendored archive is used as it is, so a closed site needs no chart repository.
pub fn chart_deps(chart: &str) -> Result<()> {
    if exec::lossy("helm", &["dependency", "list", chart])
        .is_some_and(|listing| deps_vendored(&listing))
    {
        return Ok(());
    }
    if exec::succeeds("helm", &["dependency", "build", chart]) {
        return Ok(());
    }
    exec::output("helm", &["dependency", "update", chart]).map(|_| ())
}

/// Runs a tool with this text on standard input, and drops its standard output.
pub fn pipe_in(program: &str, args: &[&str], input: &str) -> Result<()> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("cannot run {program}"))?;
    child
        .stdin
        .take()
        .context("no standard input")?
        .write_all(input.as_bytes())?;
    let out = child.wait_with_output()?;
    if !out.status.success() {
        bail!(
            "{program} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

/// The images that the local cluster pulls: the `local` lines of the image list.
fn warm_list(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|l| {
            let mut words = l.split_whitespace();
            let (class, image) = (words.next()?, words.next()?);
            (class == "local").then(|| image.to_string())
        })
        .collect()
}

/// A reference split the way a registry client splits it.
#[derive(Debug, PartialEq, Eq)]
struct ImageRef {
    host: String,
    path: String,
    reference: String,
    tag: String,
}

/// Strict mode, set by `TABKIT_CLUSTER_STRICT`. CI uses it, so an image that the list misses fails there first.
fn strict() -> bool {
    variable("TABKIT_CLUSTER_STRICT").is_some_and(|v| v != "0")
}

/// The upstream host that a sync URL of zot serves. mirror.gcr.io is a cache of Docker Hub.
fn sync_host(url: &str) -> String {
    let host = url
        .split("://")
        .last()
        .unwrap_or(url)
        .split('/')
        .next()
        .unwrap_or_default();
    match host {
        "registry-1.docker.io" | "mirror.gcr.io" | "index.docker.io" => "docker.io".to_string(),
        other => other.to_string(),
    }
}

/// The local zot config in strict mode. Each upstream syncs only the repositories that the image list names on its host.
/// An upstream with no listed repository goes.
fn strict_zot_config(config: &str, refs: &str) -> Result<String> {
    let docs = tabkit_core::yaml::load(config)?;
    let mut value = docs
        .first()
        .map(yaml_json)
        .context("the zot config is empty")?;
    let images: Vec<ImageRef> = refs
        .lines()
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| line.split_whitespace().last())
        .map(ImageRef::parse)
        .collect();
    let registries = value["extensions"]["sync"]["registries"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|mut registry| {
            let host = sync_host(registry["urls"][0].as_str().unwrap_or_default());
            let paths: std::collections::BTreeSet<&str> = images
                .iter()
                .filter(|image| image.host == host)
                .map(|image| image.path.as_str())
                .collect();
            if paths.is_empty() {
                return None;
            }
            registry["content"] = paths
                .into_iter()
                .map(|path| serde_json::json!({ "prefix": path }))
                .collect();
            Some(registry)
        })
        .collect::<Vec<_>>();
    value["extensions"]["sync"]["registries"] = registries.into();
    Ok(serde_json::to_string_pretty(&value)?)
}

/// Each repository of the local zot that the image list misses. A first-party name has no namespace, so it never counts.
fn unlisted_repositories(catalog: &serde_json::Value, refs: &str) -> Vec<String> {
    let listed: std::collections::BTreeSet<String> = refs
        .lines()
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| line.split_whitespace().last())
        .map(|reference| ImageRef::parse(reference).path)
        .collect();
    catalog["repositories"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|repository| repository.as_str())
        .filter(|repository| repository.contains('/') && !listed.contains(*repository))
        .map(str::to_string)
        .collect()
}

/// A warning, not a failure: the local cluster stays open for experiments, and strict CI catches the gap later.
fn warn_unlisted() {
    let refs = fs::read_to_string("infra/local/image-refs.txt").unwrap_or_default();
    let Some(body) = exec::lossy(
        "curl",
        &[
            "-sf",
            "--noproxy",
            "*",
            "--max-time",
            "10",
            "http://127.0.0.1:5000/v2/_catalog?n=10000",
        ],
    ) else {
        return;
    };
    let Ok(catalog) = serde_json::from_str::<serde_json::Value>(&body) else {
        return;
    };
    let missing = unlisted_repositories(&catalog, &refs);
    if missing.is_empty() {
        return;
    }
    warn(&format!(
        "zot fetched {} image repository(s) that infra/local/image-refs.txt misses. Strict CI and a closed site fail on them",
        missing.len()
    ));
    for repository in missing {
        detail(&format!("· {repository}"));
    }
}

/// The node image that kind.yaml pins, if it pins one.
fn kind_node_image(config: &str) -> Option<String> {
    config.lines().find_map(|line| {
        line.trim()
            .strip_prefix("image:")
            .map(|image| image.trim().trim_matches('"').to_string())
            .filter(|image| !image.is_empty())
    })
}

/// The JSON of a YAML node. zot reads either format, and JSON is the one that serde writes.
fn yaml_json(node: &saphyr::MarkedYaml<'_>) -> serde_json::Value {
    use saphyr::{Scalar, YamlData};
    use serde_json::Value;
    match &node.data {
        YamlData::Value(Scalar::String(s)) => Value::from(s.to_string()),
        YamlData::Value(Scalar::Integer(n)) => Value::from(*n),
        YamlData::Value(Scalar::FloatingPoint(n)) => Value::from(n.into_inner()),
        YamlData::Value(Scalar::Boolean(b)) => Value::from(*b),
        YamlData::Sequence(items) => items.iter().map(yaml_json).collect(),
        YamlData::Mapping(map) => map
            .iter()
            .filter_map(|(k, v)| tabkit_core::yaml::text(k).map(|k| (k, yaml_json(v))))
            .collect::<serde_json::Map<_, _>>()
            .into(),
        _ => Value::Null,
    }
}

/// The local zot config of a site with a mirror. Each upstream host of the image list syncs from the mirror, which
/// holds it under a path of its host name. zot tries the hosts in turn, as it tries the upstreams.
fn mirrored_zot_config(config: &str, refs: &str, mirror: &str) -> Result<String> {
    let docs = tabkit_core::yaml::load(config)?;
    let mut value = docs
        .first()
        .map(yaml_json)
        .context("the zot config is empty")?;
    let hosts: std::collections::BTreeSet<String> = refs
        .lines()
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| line.split_whitespace().last())
        .map(|reference| ImageRef::parse(reference).host)
        .collect();
    let registries: Vec<serde_json::Value> = hosts
        .iter()
        .map(|host| {
            serde_json::json!({
                "urls": [format!("http://{mirror}")],
                "onDemand": true,
                "tlsVerify": false,
                "content": [{ "prefix": format!("{host}/**"), "destination": "/", "stripPrefix": true }],
            })
        })
        .collect();
    if registries.is_empty() {
        bail!("infra/local/image-refs.txt names no image, so the mirror has no host to sync");
    }
    value["extensions"]["sync"]["registries"] = registries.into();
    Ok(serde_json::to_string_pretty(&value)?)
}

impl ImageRef {
    fn parse(image: &str) -> Self {
        let (mut host, mut path) = ("docker.io".to_string(), image.to_string());
        if let Some((first, rest)) = image.split_once('/')
            && (first.contains('.') || first.contains(':') || first == "localhost")
        {
            host = first.to_string();
            path = rest.to_string();
        }
        let mut reference = String::new();
        if let Some((name, digest)) = path.clone().split_once('@') {
            reference = digest.to_string();
            path = name.to_string();
        }
        let mut tag = String::new();
        let last = path.rsplit('/').next().unwrap_or(&path).to_string();
        if let Some((_, value)) = last.split_once(':') {
            tag = value.to_string();
            path.truncate(path.len() - value.len() - 1);
        }
        if host == "docker.io" && !path.contains('/') {
            path = format!("library/{path}");
        }
        if reference.is_empty() {
            reference.clone_from(&tag);
        }
        Self {
            host,
            path,
            reference,
            tag,
        }
    }

    /// The tags API reads local storage only, so it answers without a call to the upstream.
    fn cached(&self) -> bool {
        if self.tag.is_empty() {
            return false;
        }
        let url = format!("http://127.0.0.1:5000/v2/{}/tags/list", self.path);
        let Some(body) = exec::lossy("curl", &["-sf", "--noproxy", "*", "--max-time", "10", &url])
        else {
            return false;
        };
        serde_json::from_str::<serde_json::Value>(&body).is_ok_and(|v| {
            v["tags"]
                .as_array()
                .is_some_and(|t| t.iter().any(|x| x == self.tag.as_str()))
        })
    }

    fn fetch(&self) -> String {
        let url = format!(
            "http://127.0.0.1:5000/v2/{}/manifests/{}?ns={}",
            self.path, self.reference, self.host
        );
        let mut status = "000".to_string();
        for attempt in 1..=3 {
            status = exec::lossy("curl", &["-s", "-o", "/dev/null", "-w", "%{http_code}", "--noproxy", "*", "--max-time", "900", "-H", "Accept: application/vnd.oci.image.index.v1+json,application/vnd.docker.distribution.manifest.list.v2+json,application/vnd.docker.distribution.manifest.v2+json", &url])
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "000".to_string());
            if status == "200" {
                break;
            }
            if attempt < 3 {
                sleep(attempt * 5);
            }
        }
        status
    }
}

fn report_missed(paths: &[String]) {
    detail(&format!("{REGISTRY} log for the images that missed:"));
    let logs = Command::new("docker").args(["logs", REGISTRY]).output();
    let text = logs.map_or_default(|o| {
        format!(
            "{}{}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        )
    });
    let own: Vec<&str> = text
        .lines()
        .filter(|l| paths.iter().any(|p| l.contains(p.as_str())))
        .collect();
    let is_error = |l: &&&str| {
        let lower = l.to_lowercase();
        [
            "\"level\":\"error\"",
            "\"level\":\"warn\"",
            "denied",
            "unauthorized",
            "toomanyrequests",
            "rate limit",
            "ratelimit",
            "rate-limit",
            "error",
        ]
        .iter()
        .any(|w| lower.contains(w))
    };
    let errors: Vec<&&str> = own.iter().filter(is_error).collect();
    if !errors.is_empty() {
        for line in &errors[errors.len().saturating_sub(20)..] {
            eprintln!("      {line}");
        }
    } else if !own.is_empty() {
        detail("  sync attempted, no error logged. This is a truncated read, so run it again");
        for line in &own[own.len().saturating_sub(10)..] {
            eprintln!("      {line}");
        }
    } else {
        detail("  no sync attempted. The fault is the reference, not the upstream");
    }
}

fn patch_corefile(corefile: &str, domain: &str) -> String {
    let escaped = domain.replace('.', r"\.");
    let stanza = format!(
        "rewrite stop {{\n    name exact {domain} traefik.kube-system.svc.cluster.local\n    answer auto\n}}\nrewrite stop {{\n    name regex (.*)\\.{escaped} traefik.kube-system.svc.cluster.local\n    answer auto\n}}"
    );
    let mut lines = corefile.lines();
    let first = lines.next().unwrap_or_default();
    let rest: Vec<&str> = lines.collect();
    format!("{first}\n{stanza}\n{}\n", rest.join("\n"))
}

fn endpoint_slice(name: &str, namespace: &str, port: &str, gateway: &str) -> String {
    format!(
        "apiVersion: discovery.k8s.io/v1\nkind: EndpointSlice\nmetadata:\n  name: {name}-dev\n  namespace: {namespace}\n  labels:\n    kubernetes.io/service-name: {name}-dev\naddressType: IPv4\nports:\n  - name: http\n    port: {port}\n    protocol: TCP\nendpoints:\n  - addresses: [\"{gateway}\"]\n    conditions: {{ ready: true }}\n"
    )
}

/// `tabkit-ops cluster <verb> [args]`.
pub fn run(args: &[String]) -> Result<()> {
    let verb = args.first().map_or("up", String::as_str);
    let rest = args.get(1..).unwrap_or_default();
    require_tools(&["docker", "kind", "kubectl", "helm"])?;
    let cluster = Cluster::local()?;
    match verb {
        "up" => cluster.up(),
        "stop" => cluster.stop(),
        "down" => cluster.down(),
        "heal" => cluster.heal(),
        "status" => cluster.status(),
        "add" => {
            if rest.is_empty() {
                bail!("usage: just cluster-add <service|app|chart>...");
            }
            for name in rest {
                match Cluster::classify(name)? {
                    "chart" => deploy::platform_deploy(&cluster, name)?,
                    _ => deploy::service_deploy(&cluster, name, &mut Vec::new())?,
                }
            }
            Ok(())
        }
        "remove" => cluster.remove(
            rest.first()
                .context("usage: just cluster-remove <service|app|chart>")?,
        ),
        "glue" => {
            cluster.require()?;
            match rest {
                [name, port, ..] => cluster.stage_glue(Some((name, port))),
                _ => cluster.stage_glue(None),
            }
        }
        other => {
            bail!("unknown verb '{other}'. Use up, stop, down, heal, status, add, remove, or glue")
        }
    }
}

/// The free space that a cluster needs on the disk of Docker. Below it, kubelet evicts pods partway through `up`.
const MIN_FREE_GB: u64 = 15;

/// Fails in seconds on a host that is too full, before an `up` hangs on evicted pods.
fn preflight_disk() -> Result<()> {
    let root = exec::output("docker", &["info", "-f", "{{.DockerRootDir}}"])?;
    let root = root.trim();
    let df = exec::output("df", &["--output=avail", "-B1G", root])?;
    let free = df
        .lines()
        .last()
        .and_then(|l| l.trim().parse::<u64>().ok())
        .with_context(|| format!("cannot read the free space of {root} from df"))?;
    if free < MIN_FREE_GB {
        bail!(
            "only {free}GB is free on {root}, and a cluster needs {MIN_FREE_GB}GB. Free the host first: `docker system df` shows what Docker holds, and `nix-store --gc` frees the Nix store"
        );
    }
    Ok(())
}

/// The first node that reports disk or memory pressure, from `<node> <true condition>...` lines.
fn pressured(text: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let mut words = line.split_whitespace();
        let node = words.next()?;
        words
            .find(|w| *w == "DiskPressure" || *w == "MemoryPressure")
            .map(|w| format!("node {node} reports {w}"))
    })
}

/// The appVersion of a Chart.yaml.
fn app_version(chart: &str) -> Option<String> {
    chart
        .lines()
        .find_map(|line| line.strip_prefix("appVersion:"))
        .map(|value| value.trim().trim_matches('"').trim_matches('\'').to_owned())
        .filter(|value| !value.is_empty())
}

/// The app version of the one release of a `helm list -o json`.
fn released_app_version(json: &str) -> Option<String> {
    let list: serde_json::Value = serde_json::from_str(json).ok()?;
    list.as_array()?
        .first()?
        .get("app_version")?
        .as_str()
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_node_under_pressure_is_named() {
        let text = "platform-full-control-plane DiskPressure Ready\n";
        assert_eq!(
            super::pressured(text).as_deref(),
            Some("node platform-full-control-plane reports DiskPressure")
        );
    }

    #[test]
    fn a_ready_node_is_not_under_pressure() {
        assert_eq!(
            super::pressured("platform-full-control-plane Ready\n"),
            None
        );
        assert_eq!(super::pressured(""), None);
    }

    use super::*;

    #[test]
    fn a_traefik_chart_bump_upgrades_the_local_edge() {
        let chart =
            "apiVersion: v2\nname: traefik\nversion: \"2026.11.0\"\nappVersion: \"3.8.3\"\n";
        assert_eq!(app_version(chart).as_deref(), Some("3.8.3"));
        let list = r#"[{"name":"traefik","chart":"traefik-2026.11.0","app_version":"3.8.0"}]"#;
        assert_eq!(released_app_version(list).as_deref(), Some("3.8.0"));
        assert_ne!(app_version(chart), released_app_version(list));
        assert_eq!(released_app_version("[]"), None);
    }

    #[test]
    fn splits_each_shape_of_reference() {
        assert_eq!(
            ImageRef::parse("postgres:19-alpine"),
            ImageRef {
                host: "docker.io".into(),
                path: "library/postgres".into(),
                reference: "19-alpine".into(),
                tag: "19-alpine".into()
            }
        );
        assert_eq!(ImageRef::parse("alpine/k8s:1.37.2").path, "alpine/k8s");
        assert_eq!(ImageRef::parse("alpine/k8s:1.37.2").host, "docker.io");
        let pinned = ImageRef::parse("quay.io/cilium/cilium:v1.20@sha256:abc");
        assert_eq!(
            (
                pinned.host.as_str(),
                pinned.path.as_str(),
                pinned.reference.as_str(),
                pinned.tag.as_str()
            ),
            ("quay.io", "cilium/cilium", "sha256:abc", "v1.20")
        );
        assert_eq!(ImageRef::parse("registry:5000/a/b:1").host, "registry:5000");
    }

    #[test]
    fn the_cluster_warms_only_the_local_images() {
        let text = "# header\n\nlocal a:1\nlocal b:1\ndeployed c:1\n";
        assert_eq!(warm_list(text), vec!["a:1", "b:1"]);
    }

    #[test]
    fn the_coredns_rewrite_opens_the_default_block() {
        let patched = patch_corefile(".:53 {\n    errors\n}\n", "dev.localtest.me");
        assert!(patched.starts_with(".:53 {\nrewrite stop {\n    name exact dev.localtest.me "));
        assert!(patched.contains(r"name regex (.*)\.dev\.localtest\.me "));
        assert!(patched.ends_with("    errors\n}\n"));
    }

    #[test]
    fn a_mirror_site_syncs_each_host_from_the_mirror() {
        let config = "storage:\n  dedupe: false\nhttp:\n  port: \"5000\"\nextensions:\n  sync:\n    enable: true\n    registries:\n      - urls: [\"https://quay.io\"]\n";
        let refs =
            "# a comment\nlocal alpine/k8s:1.37.2\nlocal quay.io/cilium/cilium:v1.19.0@sha256:aa\n";
        let out: serde_json::Value =
            serde_json::from_str(&mirrored_zot_config(config, refs, "10.0.10.1:5000").unwrap())
                .unwrap();
        assert_eq!(out["storage"]["dedupe"], false);
        assert_eq!(out["http"]["port"], "5000");
        let registries = out["extensions"]["sync"]["registries"].as_array().unwrap();
        assert_eq!(registries.len(), 2);
        assert_eq!(registries[0]["urls"][0], "http://10.0.10.1:5000");
        assert_eq!(registries[0]["content"][0]["prefix"], "docker.io/**");
        assert_eq!(registries[1]["content"][0]["prefix"], "quay.io/**");
        assert_eq!(registries[1]["content"][0]["stripPrefix"], true);
    }

    #[test]
    fn reads_the_node_image_of_kind_yaml() {
        let config = "kind: Cluster\nnodes:\n  - role: control-plane\n    image: kindest/node:v1.37.0@sha256:ab\n";
        assert_eq!(
            kind_node_image(config).as_deref(),
            Some("kindest/node:v1.37.0@sha256:ab")
        );
        assert_eq!(kind_node_image("kind: Cluster\n"), None);
    }

    #[test]
    fn strict_mode_syncs_only_the_listed_repositories() {
        let config = "extensions:\n  sync:\n    registries:\n      - urls: [\"https://registry-1.docker.io\", \"https://mirror.gcr.io\"]\n        content:\n          - prefix: \"*/*/**\"\n      - urls: [\"https://quay.io\"]\n        content:\n          - prefix: \"*/*/**\"\n      - urls: [\"https://ghcr.io\"]\n        content:\n          - prefix: \"*/*/**\"\n";
        let refs = "# header\nlocal traefik:v3\nlocal foxcpp/maddy:0.9\nlocal quay.io/cilium/cilium:v1@sha256:aa\n";
        let out: serde_json::Value =
            serde_json::from_str(&strict_zot_config(config, refs).unwrap()).unwrap();
        let registries = out["extensions"]["sync"]["registries"].as_array().unwrap();
        assert_eq!(registries.len(), 2);
        assert_eq!(
            registries[0]["content"],
            serde_json::json!([{ "prefix": "foxcpp/maddy" }, { "prefix": "library/traefik" }])
        );
        assert_eq!(
            registries[1]["content"],
            serde_json::json!([{ "prefix": "cilium/cilium" }])
        );
    }

    #[test]
    fn warns_on_a_repository_that_the_list_misses() {
        let catalog =
            serde_json::json!({ "repositories": ["library/traefik", "frontend", "bitnami/redis"] });
        let refs = "local traefik:v3\n";
        assert_eq!(unlisted_repositories(&catalog, refs), vec!["bitnami/redis"]);
    }

    #[test]
    fn a_vendored_chart_needs_no_repository() {
        let ok = "NAME\tVERSION\tREPOSITORY\tSTATUS\ncilium\t1.20.5\thttps://helm.cilium.io\tok\n";
        let missing =
            "NAME\tVERSION\tREPOSITORY\tSTATUS\ncilium\t1.20.5\thttps://helm.cilium.io\tmissing\n";
        assert!(deps_vendored(ok));
        assert!(!deps_vendored(missing));
        assert!(!deps_vendored("WARNING: no dependencies at charts\n"));
    }
}
