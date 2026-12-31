//! What a failed chart install left behind, so the log of `cluster up` names the cause and not only a timeout.

use serde_json::Value;

use super::cluster::Cluster;
use super::{detail, warn};

/// The admission controller of Kyverno answers in the API server's time, so its log is read for this long back.
const KYVERNO_LOG_WINDOW: &str = "15m";
/// The most lines that one diagnostic section prints.
const SECTION_LINES: usize = 40;

/// Prints what the namespace of a release that did not install holds: its pods and Jobs, its recent events, and a
/// description of each workload that is not ready. Then it prints the admission denials of Kyverno. Each read is best
/// effort.
pub fn after_failed_install(cluster: &Cluster, release: &str, namespace: &str) {
    warn(&format!(
        "{release} did not install. What the namespace {namespace} holds:"
    ));
    section(
        cluster,
        "pods and jobs",
        &["-n", namespace, "get", "pods,jobs", "-o", "wide"],
    );
    let events = cluster
        .klossy(&["-n", namespace, "get", "events", "--sort-by=.lastTimestamp"])
        .unwrap_or_default();
    print_tail("recent events", &events);
    let pods = cluster.klossy(&["-n", namespace, "get", "pods", "-o", "json"]);
    let jobs = cluster.klossy(&["-n", namespace, "get", "jobs", "-o", "json"]);
    for (kind, name) in not_ready(
        pods.as_deref().unwrap_or_default(),
        jobs.as_deref().unwrap_or_default(),
    ) {
        section(
            cluster,
            &format!("{kind}/{name}"),
            &["-n", namespace, "describe", kind, &name],
        );
    }
    if cluster.kok(&[
        "-n",
        "kyverno",
        "get",
        "deploy",
        "kyverno-admission-controller",
    ]) {
        let since = format!("--since={KYVERNO_LOG_WINDOW}");
        let log = cluster
            .klossy(&[
                "-n",
                "kyverno",
                "logs",
                "deploy/kyverno-admission-controller",
                &since,
            ])
            .unwrap_or_default();
        let trouble = admission_trouble(&log);
        print_tail(
            "Kyverno admission denials and timeouts",
            &trouble.join("\n"),
        );
    }
}

fn section(cluster: &Cluster, title: &str, args: &[&str]) {
    print_tail(title, &cluster.klossy(args).unwrap_or_default());
}

/// The last lines of a section, so one noisy read cannot hide the others.
fn print_tail(title: &str, text: &str) {
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    detail(&format!("── {title}"));
    if lines.is_empty() {
        detail("(nothing)");
        return;
    }
    for line in &lines[lines.len().saturating_sub(SECTION_LINES)..] {
        detail(line);
    }
}

/// The Jobs that have not succeeded, and the pods that are neither done nor running with every container ready. The
/// input is the JSON of `kubectl get jobs` and `kubectl get pods`. A Helm hook that never finishes is one of these.
fn not_ready(pods: &str, jobs: &str) -> Vec<(&'static str, String)> {
    let items = |json: &str| -> Vec<Value> {
        serde_json::from_str::<Value>(json)
            .ok()
            .and_then(|v| v["items"].as_array().cloned())
            .unwrap_or_default()
    };
    let mut found = Vec::new();
    for job in items(jobs) {
        if job["status"]["succeeded"].as_u64().unwrap_or(0) == 0 {
            found.push((
                "job",
                job["metadata"]["name"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
            ));
        }
    }
    for pod in items(pods) {
        let phase = pod["status"]["phase"].as_str().unwrap_or_default();
        let ready = pod["status"]["containerStatuses"]
            .as_array()
            .is_some_and(|all| all.iter().all(|c| c["ready"] == true));
        if phase == "Succeeded" || (phase == "Running" && ready) {
            continue;
        }
        found.push((
            "pod",
            pod["metadata"]["name"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
        ));
    }
    found
}

/// The lines of the admission controller's log that deny a request or time out on one.
fn admission_trouble(log: &str) -> Vec<&str> {
    const SIGNS: [&str; 6] = [
        "denied",
        "deny",
        "blocked",
        "timeout",
        "deadline exceeded",
        "failed",
    ];
    log.lines()
        .filter(|line| {
            let lower = line.to_lowercase();
            SIGNS.iter().any(|sign| lower.contains(sign))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hook_job_that_has_not_finished_is_not_ready() {
        let jobs = r#"{"items":[
            {"metadata":{"name":"argocd-redis-secret-init"},"status":{"active":1}},
            {"metadata":{"name":"done"},"status":{"succeeded":1}}]}"#;
        let pods = r#"{"items":[
            {"metadata":{"name":"argocd-redis-secret-init-x"},"status":{"phase":"Pending"}},
            {"metadata":{"name":"server"},"status":{"phase":"Running","containerStatuses":[{"ready":true}]}},
            {"metadata":{"name":"starting"},"status":{"phase":"Running","containerStatuses":[{"ready":false}]}},
            {"metadata":{"name":"finished"},"status":{"phase":"Succeeded"}}]}"#;
        assert_eq!(
            not_ready(pods, jobs),
            [
                ("job", "argocd-redis-secret-init".to_owned()),
                ("pod", "argocd-redis-secret-init-x".to_owned()),
                ("pod", "starting".to_owned()),
            ]
        );
        assert_eq!(not_ready("", "not json"), Vec::<(&str, String)>::new());
    }

    #[test]
    fn the_kyverno_log_keeps_only_denials_and_timeouts() {
        let log = "info: admitted pod\nerror: admission request denied by policy require-digest\nwarn: context deadline exceeded calling the registry\ninfo: ok";
        assert_eq!(
            admission_trouble(log),
            [
                "error: admission request denied by policy require-digest",
                "warn: context deadline exceeded calling the registry"
            ]
        );
    }
}
