//! The bundle of ADR-1300 of tabkit: the Nix closure, the images, and the repository, carried across an air gap.

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use super::egress::full_name;
use super::files::TempDir;
use super::{detail, exec, ok, step};

const USAGE: &str = "usage: tabkit-ops bundle export <file.tar.zst> --key <nix-signing-key> [--images <list>] [installable...]\n       tabkit-ops bundle import <file.tar.zst> [--registry <host:port>] [--plain-http] [--forge <git-url>]\n       tabkit-ops bundle sync <list> --registry <host:port> [--plain-http] [--authfile <file>]";

/// The trust policy of each copy. skopeo refuses to copy without one, and a machine outside a container host has
/// none. The pins of the image list and the signature checks of the cluster are the trust, so the copy accepts any.
const POLICY: &str = r#"{"default":[{"type":"insecureAcceptAnything"}]}"#;

/// Writes the policy into a work folder and returns the flag that names it.
fn policy_flag(work: &Path) -> Result<String> {
    let file = work.join("policy.json");
    fs::write(&file, POLICY)?;
    Ok(format!("--policy={}", path_str(&file)?))
}

/// The images of a list file: the last field of each line, without comments and blank lines.
fn images(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for name in text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| l.split_whitespace().last())
        .map(full_name)
    {
        if !out.contains(&name) {
            out.push(name);
        }
    }
    out
}

fn flag<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.windows(2)
        .find(|w| w[0] == name)
        .map(|w| w[1].as_str())
}

/// The arguments that are not flags and not flag values.
fn positional<'a>(args: &'a [String], with_value: &[&str], without: &[&str]) -> Vec<&'a str> {
    let mut out = Vec::new();
    let mut skip = false;
    for arg in args {
        if skip {
            skip = false;
        } else if with_value.contains(&arg.as_str()) {
            skip = true;
        } else if !without.contains(&arg.as_str()) {
            out.push(arg.as_str());
        }
    }
    out
}

fn path_str(path: &Path) -> Result<&str> {
    path.to_str().context("the path is not UTF-8")
}

fn export(args: &[String]) -> Result<()> {
    let rest = positional(args, &["--key", "--images"], &[]);
    let Some((file, installables)) = rest.split_first() else {
        bail!(USAGE);
    };
    let key = flag(args, "--key").context("--key names the Nix signing key of the site")?;
    let key = fs::canonicalize(key).with_context(|| format!("cannot read the key {key}"))?;
    let system = exec::output(
        "nix",
        &[
            "eval",
            "--impure",
            "--raw",
            "--expr",
            "builtins.currentSystem",
        ],
    )?;
    let default_shell = format!(".#devShells.{system}.default");
    // The shell holds only stubs, so the bundle carries every tool, and a site with no network can call each one.
    let tools = format!(".#packages.{system}.tabkit-tools");
    let installables: Vec<&str> = if installables.is_empty() {
        vec![default_shell.as_str(), tools.as_str()]
    } else {
        installables.to_vec()
    };
    let work = TempDir::new("bundle")?;
    let cache = format!(
        "file://{}?compression=zstd&secret-key={}",
        path_str(&work.0.join("nix"))?,
        path_str(&key)?
    );

    step("building the Nix paths");
    let mut build = vec!["build", "--no-link", "--max-jobs", "auto"];
    build.extend(&installables);
    exec::status("nix", &build, &[])?;

    step("copying the Nix closure, signed");
    let mut copy = vec!["copy", "--to", cache.as_str()];
    copy.extend(&installables);
    exec::status("nix", &copy, &[])?;
    // The flake inputs, so the site evaluates the flake with no network.
    exec::status("nix", &["flake", "archive", "--to", &cache], &[])?;
    // The derivations of the dev shell, so `nix develop` finds them in the store.
    exec::status(
        "nix",
        &["copy", "--derivation", "--to", &cache, &default_shell],
        &[],
    )?;

    let mut manifest = format!(
        "rev {}\nflake.lock {}\n",
        exec::output("git", &["rev-parse", "HEAD"])?.trim(),
        exec::output("sha256sum", &["flake.lock"])?
            .split_whitespace()
            .next()
            .unwrap_or_default()
    );
    for installable in &installables {
        writeln!(manifest, "nix {installable}")?;
    }

    if let Some(list) = flag(args, "--images") {
        let names =
            images(&fs::read_to_string(list).with_context(|| format!("cannot read {list}"))?);
        step(&format!("copying {} images", names.len()));
        let policy = policy_flag(&work.0)?;
        for (index, name) in names.iter().enumerate() {
            let layout = work.0.join("images").join(index.to_string());
            fs::create_dir_all(&layout)?;
            detail(name);
            exec::status(
                "skopeo",
                &[
                    &policy,
                    "copy",
                    "-q",
                    "--retry-times",
                    "3",
                    "--multi-arch",
                    "all",
                    "--preserve-digests",
                    &format!("docker://{name}"),
                    &format!("dir:{}", path_str(&layout)?),
                ],
                &[],
            )?;
            writeln!(manifest, "image {index} {name}")?;
        }
    }

    step("bundling the repository");
    exec::status(
        "git",
        &[
            "bundle",
            "create",
            path_str(&work.0.join("repo.bundle"))?,
            "--all",
        ],
        &[],
    )?;
    fs::write(work.0.join("manifest.txt"), &manifest)?;

    step(&format!("writing {file}"));
    exec::status(
        "tar",
        &["--zstd", "-cf", file, "-C", path_str(&work.0)?, "."],
        &[],
    )?;
    ok(&format!(
        "{file} holds the bundle of {}",
        manifest.lines().next().unwrap_or_default()
    ));
    Ok(())
}

fn import(args: &[String]) -> Result<()> {
    let rest = positional(args, &["--registry", "--forge"], &["--plain-http"]);
    let [file] = rest.as_slice() else {
        bail!(USAGE);
    };
    let work = TempDir::new("bundle-import")?;
    step(&format!("unpacking {file}"));
    exec::status(
        "tar",
        &["--zstd", "-xf", file, "-C", path_str(&work.0)?],
        &[],
    )?;
    let manifest =
        fs::read_to_string(work.0.join("manifest.txt")).context("the bundle has no manifest")?;

    // Each check of the arguments comes before the first change to the site.
    let image_lines: Vec<(&str, &str)> = manifest
        .lines()
        .filter_map(|l| l.strip_prefix("image "))
        .filter_map(|l| l.split_once(' '))
        .collect();
    let registry = flag(args, "--registry");
    if !image_lines.is_empty() && registry.is_none() {
        bail!("the bundle holds images, so pass --registry");
    }

    step("loading the Nix closure. The store checks each signature");
    let cache = format!("file://{}", path_str(&work.0.join("nix"))?);
    exec::status("nix", &["copy", "--from", &cache, "--all"], &[])?;

    if let Some(registry) = registry.filter(|_| !image_lines.is_empty()) {
        let tls = if args.iter().any(|a| a == "--plain-http") {
            "--dest-tls-verify=false"
        } else {
            "--dest-tls-verify=true"
        };
        step(&format!(
            "pushing {} images to {registry}",
            image_lines.len()
        ));
        let policy = policy_flag(&work.0)?;
        for (index, name) in image_lines {
            let layout: PathBuf = work.0.join("images").join(index);
            detail(name);
            exec::status(
                "skopeo",
                &[
                    &policy,
                    "copy",
                    "-q",
                    "--multi-arch",
                    "all",
                    "--preserve-digests",
                    tls,
                    &format!("dir:{}", path_str(&layout)?),
                    &format!("docker://{registry}/{name}"),
                ],
                &[],
            )?;
        }
    }

    if let Some(forge) = flag(args, "--forge") {
        step(&format!("pushing the repository to {forge}"));
        let mirror = work.0.join("repo.git");
        exec::status(
            "git",
            &[
                "clone",
                "--quiet",
                "--mirror",
                path_str(&work.0.join("repo.bundle"))?,
                path_str(&mirror)?,
            ],
            &[],
        )?;
        exec::status_in(&mirror, "git", &["push", "--quiet", "--mirror", forge], &[])?;
    }
    ok(&format!(
        "imported {}",
        manifest.lines().next().unwrap_or_default()
    ));
    Ok(())
}

/// The images of a list that the site registry lacks, in the order of the list.
fn lacking(names: &[String], present: impl Fn(&str) -> bool) -> Vec<&str> {
    names
        .iter()
        .map(String::as_str)
        .filter(|name| !present(name))
        .collect()
}

/// Copies each image of a list that the site registry lacks, straight from its upstream. A chart or base-image bump
/// needs a few new images on a closed site, and a full bundle carries every machine and cache.
fn sync(args: &[String]) -> Result<()> {
    let rest = positional(args, &["--registry", "--authfile"], &["--plain-http"]);
    let [list] = rest.as_slice() else {
        bail!(USAGE);
    };
    let registry = flag(args, "--registry").context("pass --registry")?;
    let tls = if args.iter().any(|a| a == "--plain-http") {
        "false"
    } else {
        "true"
    };
    let names = images(&fs::read_to_string(list).with_context(|| format!("cannot read {list}"))?);
    let mut target = vec![format!("--tls-verify={tls}")];
    let mut dest = vec![format!("--dest-tls-verify={tls}")];
    if let Some(file) = flag(args, "--authfile") {
        target.push(format!("--authfile={file}"));
        dest.push(format!("--dest-authfile={file}"));
    }
    step(&format!("comparing {} images with {registry}", names.len()));
    let missing = lacking(&names, |name| {
        let mut inspect = vec!["inspect", "--raw"];
        inspect.extend(target.iter().map(String::as_str));
        let reference = format!("docker://{registry}/{name}");
        inspect.push(&reference);
        exec::succeeds("skopeo", &inspect)
    });
    let work = TempDir::new("bundle-sync")?;
    let policy = policy_flag(&work.0)?;
    for name in &missing {
        detail(&format!("copying {name}"));
        let mut copy = vec![
            policy.as_str(),
            "copy",
            "-q",
            "--retry-times",
            "3",
            "--multi-arch",
            "all",
            "--preserve-digests",
        ];
        copy.extend(dest.iter().map(String::as_str));
        let (from, to) = (
            format!("docker://{name}"),
            format!("docker://{registry}/{name}"),
        );
        copy.extend([from.as_str(), to.as_str()]);
        exec::status("skopeo", &copy, &[])
            .with_context(|| format!("cannot copy {name} to {registry}"))?;
    }
    ok(&format!(
        "{registry} holds every image of {list}: {} copied, {} there already",
        missing.len(),
        names.len() - missing.len()
    ));
    Ok(())
}

pub fn run(args: &[String]) -> Result<()> {
    match args.split_first() {
        Some((verb, rest)) if verb == "export" => export(rest),
        Some((verb, rest)) if verb == "import" => import(rest),
        Some((verb, rest)) if verb == "sync" => sync(rest),
        _ => bail!(USAGE),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_copy_names_its_own_trust_policy() {
        let work = TempDir::new("policy-test").unwrap();
        let flag = policy_flag(&work.0).unwrap();
        let file = flag.strip_prefix("--policy=").unwrap();
        let policy: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(file).unwrap()).unwrap();
        assert_eq!(policy["default"][0]["type"], "insecureAcceptAnything");
    }

    #[test]
    fn a_sync_copies_only_the_images_that_the_registry_lacks() {
        let names = images(
            "docker.io/library/traefik:v3.8.3\ngolang:1.27.5-alpine\ngcr.io/distroless/static@sha256:aa\n",
        );
        let there = ["docker.io/library/traefik:v3.8.3"];
        assert_eq!(
            lacking(&names, |name| there.contains(&name)),
            [
                "docker.io/library/golang:1.27.5-alpine",
                "gcr.io/distroless/static@sha256:aa"
            ]
        );
        assert_eq!(lacking(&names, |_| true), Vec::<&str>::new());
    }

    #[test]
    fn a_name_gets_its_registry() {
        assert_eq!(
            full_name("busybox:stable"),
            "docker.io/library/busybox:stable"
        );
        assert_eq!(
            full_name("alpine/k8s:1.37.2"),
            "docker.io/alpine/k8s:1.37.2"
        );
        assert_eq!(full_name("ghcr.io/a/b@sha256:00"), "ghcr.io/a/b@sha256:00");
        assert_eq!(full_name("localhost:5000/a:1"), "localhost:5000/a:1");
    }

    #[test]
    fn the_list_takes_the_last_field_once() {
        let names = images(
            "# comment\n\nbase alpine/k8s:1.37.2\nfull docker.io/alpine/k8s:1.37.2\nquay.io/x:1\n",
        );
        assert_eq!(names, ["docker.io/alpine/k8s:1.37.2", "quay.io/x:1"]);
    }

    #[test]
    fn the_flags_are_not_installables() {
        let args: Vec<String> = ["out.tar.zst", "--key", "k", ".#a", "--images", "i", ".#b"]
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(
            positional(&args, &["--key", "--images"], &[]),
            ["out.tar.zst", ".#a", ".#b"]
        );
        assert_eq!(flag(&args, "--images"), Some("i"));
    }
}
