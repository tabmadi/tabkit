//! The images that a deployed environment runs, against the image list. A chart renders most images, but an operator
//! creates more at runtime, such as the database pods of CloudNativePG. The site bundle carries only the list.

use std::collections::BTreeSet;
use std::fs;

use anyhow::{Context, Result, bail};

use super::{detail, exec, ok, step, warn};

const REFS: &str = "infra/local/image-refs.txt";

/// A reference split into its repository with the registry, its tag, and its digest.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Clone)]
pub struct Image {
    pub repository: String,
    pub tag: Option<String>,
    pub digest: Option<String>,
}

impl Image {
    /// A Docker Hub name gets its registry, and an official image gets `library/`, as a registry client reads them.
    pub fn parse(reference: &str) -> Self {
        let (name, digest) = match reference.split_once('@') {
            Some((name, digest)) => (name, Some(digest.to_string())),
            None => (reference, None),
        };
        let (name, tag) = match name.rsplit_once(':') {
            Some((path, tag)) if !tag.contains('/') => (path, Some(tag.to_string())),
            _ => (name, None),
        };
        let first = name.split('/').next().unwrap_or_default();
        let has_registry = name.contains('/')
            && (first.contains('.') || first.contains(':') || first == "localhost");
        let mut repository = if has_registry {
            name.to_string()
        } else {
            format!("docker.io/{name}")
        };
        if let Some(path) = repository.strip_prefix("docker.io/")
            && !path.contains('/')
        {
            repository = format!("docker.io/library/{path}");
        }
        Self {
            repository,
            tag,
            digest,
        }
    }

    /// A listed reference covers a running image when the repository matches and the digest or the tag matches.
    fn covered_by(&self, listed: &Self) -> bool {
        if self.repository != listed.repository {
            return false;
        }
        match (&self.digest, &listed.digest) {
            (Some(a), Some(b)) => a == b,
            _ => self.tag.is_some() && self.tag == listed.tag,
        }
    }
}

/// Every reference of the image list, in each tier.
pub fn listed(refs: &str) -> Vec<Image> {
    refs.lines()
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| line.split_whitespace().last())
        .map(Image::parse)
        .collect()
}

/// The images that the pods of a `kubectl get pods -o json` list name, with one pod that names each.
fn running(pods: &serde_json::Value) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for pod in pods["items"].as_array().into_iter().flatten() {
        let name = format!(
            "{}/{}",
            pod["metadata"]["namespace"].as_str().unwrap_or_default(),
            pod["metadata"]["name"].as_str().unwrap_or_default()
        );
        for kind in ["initContainers", "containers", "ephemeralContainers"] {
            for container in pod["spec"][kind].as_array().into_iter().flatten() {
                if let Some(image) = container["image"].as_str() {
                    out.push((image.to_string(), name.clone()));
                }
            }
        }
    }
    out
}

/// The running images that the list misses. An image under the first-party prefix of the environment is the site's own build.
fn unlisted(
    running: &[(String, String)],
    listed: &[Image],
    first_party: Option<&str>,
) -> BTreeSet<(String, String)> {
    running
        .iter()
        .filter(|(image, _)| first_party.is_none_or(|prefix| !image.starts_with(prefix)))
        .filter(|(image, _)| {
            let image = Image::parse(image);
            !listed.iter().any(|entry| image.covered_by(entry))
        })
        .cloned()
        .collect()
}

/// Whether the list names the repository of a running image at another version, so the cluster is behind git.
fn behind_git(image: &str, listed: &[Image]) -> bool {
    let image = Image::parse(image);
    listed
        .iter()
        .any(|entry| entry.repository == image.repository)
}

/// `tabkit-ops image-audit <env> [--list <file>]`: fails when a pod of the cluster that kubectl reaches runs an image
/// that the list misses. `--list` adds a list of full references, such as the node images of a site bundle.
pub fn run(args: &[String]) -> Result<()> {
    let usage = "usage: tabkit-ops image-audit <env> [--list <file>]. kubectl reaches the cluster of that environment";
    let env = args
        .first()
        .filter(|a| !a.starts_with("--"))
        .context(usage)?;
    let extra = match args.iter().position(|a| a == "--list") {
        Some(index) => {
            let file = args.get(index + 1).context(usage)?;
            fs::read_to_string(file).with_context(|| format!("cannot read {file}"))?
        }
        None => String::new(),
    };
    let values = format!("infra/gitops/platform/{env}/values.yaml");
    let first_party = fs::read_to_string(&values)
        .ok()
        .and_then(|text| super::allowlist::image_prefix(&text));
    let refs = fs::read_to_string(REFS)
        .with_context(|| format!("{REFS} is missing. Run `just gen-image-allowlist`"))?;
    step(&format!("comparing the images that {env} runs with {REFS}"));
    let pods: serde_json::Value = serde_json::from_str(
        &exec::output(
            "kubectl",
            &["get", "pods", "--all-namespaces", "-o", "json"],
        )
        .context("kubectl cannot list the pods")?,
    )
    .context("kubectl returned no pod list")?;
    let running = running(&pods);
    let mut list = listed(&refs);
    list.extend(listed(&extra));
    let missing = unlisted(&running, &list, first_party.as_deref());
    if missing.is_empty() {
        ok(&format!(
            "{} running image(s), each in {REFS}",
            running.len()
        ));
        return Ok(());
    }
    let (behind, unknown): (Vec<_>, Vec<_>) = missing
        .iter()
        .partition(|(image, _)| behind_git(image, &list));
    for (image, pod) in &unknown {
        warn(&format!("{image}, in {pod}"));
    }
    if !unknown.is_empty() {
        detail(
            "A site bundle carries only the list. Name each image above in the chart values or the generator, then run `just gen-image-allowlist`",
        );
    }
    for (image, pod) in &behind {
        warn(&format!(
            "{image}, in {pod}, is another version than the list names"
        ));
    }
    if !behind.is_empty() {
        detail(&format!(
            "The cluster runs an older chart than git. An Argo CD app rolls it on its next sync: see `kubectl -n argocd get applications`. \
             Argo CD itself rolls with `just argocd-bootstrap {env}`. On a closed site, carry the new images in with \
             `tabkit-ops bundle export` and `tabkit-ops bundle import` first"
        ));
    }
    bail!("{} running image(s) are not in {REFS}", missing.len());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_older_version_of_a_listed_image_is_behind_git() {
        let list = listed("local docker.io/traefik:v3.8.3\n");
        assert!(behind_git("traefik:v3.7.19", &list));
        assert!(!behind_git("ghcr.io/other/image:1", &list));
    }

    #[test]
    fn a_name_reads_as_a_registry_client_reads_it() {
        assert_eq!(
            Image::parse("traefik:v3").repository,
            "docker.io/library/traefik"
        );
        assert_eq!(
            Image::parse("docker.io/traefik:v3").repository,
            "docker.io/library/traefik"
        );
        assert_eq!(
            Image::parse("foxcpp/maddy:0.9").repository,
            "docker.io/foxcpp/maddy"
        );
        let pinned = Image::parse("ghcr.io/a/b:1.0@sha256:ab");
        assert_eq!(pinned.repository, "ghcr.io/a/b");
        assert_eq!(pinned.tag.as_deref(), Some("1.0"));
        assert_eq!(pinned.digest.as_deref(), Some("sha256:ab"));
        assert_eq!(
            Image::parse("registry:5000/a:1").repository,
            "registry:5000/a"
        );
    }

    #[test]
    fn finds_the_images_that_the_list_misses() {
        let pods = serde_json::json!({ "items": [{
            "metadata": { "namespace": "db", "name": "pg-1" },
            "spec": {
                "initContainers": [{ "image": "ghcr.io/cloudnative-pg/cloudnative-pg:1.28" }],
                "containers": [
                    { "image": "ghcr.io/cloudnative-pg/postgresql:18@sha256:aa" },
                    { "image": "registry.site/app/api@sha256:bb" },
                    { "image": "traefik:v3.7" }
                ]
            }
        }]});
        let listed = listed(
            "# header\nbase docker.io/traefik:v3.7\nfull ghcr.io/cloudnative-pg/cloudnative-pg:1.28\n",
        );
        let missing = unlisted(&running(&pods), &listed, Some("registry.site/app/"));
        assert_eq!(
            missing
                .into_iter()
                .map(|(image, _)| image)
                .collect::<Vec<_>>(),
            vec!["ghcr.io/cloudnative-pg/postgresql:18@sha256:aa"]
        );
    }
}
