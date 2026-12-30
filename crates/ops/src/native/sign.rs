//! Signs a published image and attaches its SBOM and provenance. The key lives only in a private temp folder.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde_json::json;

use super::{exec, ok, step};

const PRIVATE: &str = "infra/auth/cosign/signing-key.enc.yaml";

/// A signing config with no transparency log and no timestamp authority. cosign 3 then writes each signature and
/// attestation as a Sigstore bundle that the platform key alone vouches for, and it reaches no outside service.
const SIGNING_CONFIG: &str = r#"{"mediaType":"application/vnd.dev.sigstore.signingconfig.v0.2+json","rekorTlogConfig":{},"tsaConfig":{}}"#;

/// A private folder that is deleted on every exit path.
struct Work(PathBuf);

impl Work {
    fn new() -> Result<Self> {
        let dir =
            std::env::temp_dir().join(format!("tabkit-sign-{}-{}", std::process::id(), nanos()?));
        fs::create_dir(&dir).context("cannot create the private folder")?;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
        Ok(Self(dir))
    }

    fn file(&self, name: &str) -> String {
        self.0.join(name).to_string_lossy().into_owned()
    }
}

impl Drop for Work {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn nanos() -> Result<u128> {
    Ok(std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos())
}

fn write_private(path: &str, body: &str) -> Result<()> {
    fs::write(path, body).with_context(|| format!("cannot write {path}"))?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    Ok(())
}

fn env_or(name: &str, default: &str) -> String {
    std::env::var(name)
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| default.to_string())
}

fn now() -> Result<String> {
    Ok(exec::output("date", &["-u", "+%Y-%m-%dT%H:%M:%SZ"])?
        .trim()
        .to_string())
}

fn run_url() -> String {
    format!(
        "{}/{}/actions/runs/{}",
        env_or("GITHUB_SERVER_URL", "https://github.com"),
        env_or("GITHUB_REPOSITORY", "unknown"),
        env_or("GITHUB_RUN_ID", "0")
    )
}

fn provenance(started: &str) -> serde_json::Value {
    let repo = format!(
        "{}/{}",
        env_or("GITHUB_SERVER_URL", "https://github.com"),
        env_or("GITHUB_REPOSITORY", "unknown")
    );
    let run = run_url();
    json!({
        "buildDefinition": {
            "buildType": "https://github.com/actions/runner",
            "externalParameters": { "repository": repo, "ref": env_or("GITHUB_REF", "unknown") },
            "resolvedDependencies": [{ "uri": repo, "digest": { "gitCommit": env_or("GITHUB_SHA", "unknown") } }]
        },
        "runDetails": {
            "builder": { "id": run },
            "metadata": { "invocationId": run, "startedOn": started }
        }
    })
}

/// The service name of `<registry>/<path>/<name>@sha256:<digest>`.
fn service(image: &str) -> &str {
    let name = image.rsplit('/').next().unwrap_or(image);
    name.split('@').next().unwrap_or(name)
}

/// A failed record never fails the build, because the image is already signed and attested.
fn file_record(work: &Work, image: &str) -> Result<()> {
    let (name, digest) = image.split_once('@').context("the image has a digest")?;
    let line = json!({
        "event": "signed", "image": name, "digest": digest,
        "commit": env_or("GITHUB_SHA", "unknown"), "ref": env_or("GITHUB_REF", "unknown"),
        "run": run_url(), "signed_at": now()?, "sbom": true, "provenance": true
    });
    let stream = json!({ "service": service(image), "env": env_or("SUPPLY_CHAIN_ENV", "dev"), "job": "supply-chain-build" });
    super::loki::push(&stream, &line, &work.0)
}

pub fn run(args: &[String]) -> Result<()> {
    let Some(image) = args.first().filter(|a| !a.is_empty()) else {
        bail!("usage: just ci-sign <image>@sha256:<digest>");
    };
    if !image.contains("@sha256:") {
        bail!("refusing to sign a tag: pass an image by digest, per ADR-0113. Got: {image}");
    }
    // A runner that holds the key as a file sets COSIGN_KEY_FILE and COSIGN_PASSWORD. Then sops is not needed.
    let given = std::env::var("COSIGN_KEY_FILE")
        .ok()
        .filter(|v| !v.is_empty());
    if given.is_none() && !Path::new(PRIVATE).is_file() {
        bail!("no signing key at {PRIVATE}. Run 'just secrets-cosign' once, at bootstrap");
    }
    super::release::scan_image(image)?;
    let work = Work::new()?;

    let (key_file, password) = if let Some(file) = given {
        let password = std::env::var("COSIGN_PASSWORD")
            .context("COSIGN_KEY_FILE is set, so COSIGN_PASSWORD must be set too")?;
        (file, password)
    } else {
        step("decrypting the signing key");
        let secret = exec::output("sops", &["-d", PRIVATE])?;
        let key = string_data(&secret, "cosign.key")?;
        let password = string_data(&secret, "COSIGN_PASSWORD")?;
        let key_file = work.file("cosign.key");
        write_private(&key_file, &format!("{}\n", key.trim_end()))?;
        (key_file, password)
    };
    let envs = [("COSIGN_PASSWORD", password.as_str())];
    let config = work.file("signing-config.json");
    fs::write(&config, SIGNING_CONFIG)?;

    step(&format!("signing {image}"));
    retry(
        "cosign",
        &cosign(&["sign"], &config, &key_file, image),
        &envs,
    )?;

    step("generating the SPDX SBOM");
    let sbom = work.file("sbom.spdx.json");
    retry(
        "trivy",
        &["image", "--format", "spdx-json", "--output", &sbom, image],
        &[],
    )?;

    step("attaching the SBOM and the provenance");
    retry(
        "cosign",
        &cosign(
            &["attest", "--type", "spdxjson", "--predicate", &sbom],
            &config,
            &key_file,
            image,
        ),
        &envs,
    )?;
    let started = match std::env::var("BUILD_STARTED_AT") {
        Ok(value) if !value.is_empty() => value,
        _ => now()?,
    };
    let predicate = work.file("provenance.json");
    fs::write(&predicate, provenance(&started).to_string())?;
    retry(
        "cosign",
        &cosign(
            &[
                "attest",
                "--type",
                "slsaprovenance1",
                "--predicate",
                &predicate,
            ],
            &config,
            &key_file,
            image,
        ),
        &envs,
    )?;

    step("filing the supply-chain record");
    file_record(&work, image)?;
    ok(&format!("signed, SBOM and provenance attached: {image}"));
    Ok(())
}

/// The arguments of one cosign call that signs with the platform key, per ADR-0113 of the platform: the command, then
/// the signing config that names no outside service, the key, and the image by digest.
fn cosign<'a>(command: &[&'a str], config: &'a str, key: &'a str, image: &'a str) -> Vec<&'a str> {
    let mut args = command.to_vec();
    args.extend(["--yes", "--signing-config", config, "--key", key, image]);
    args
}

/// Runs a tool that talks to the registry, with up to three tries. A registry can answer 503 for a moment in a
/// full publish, and every step here writes the same result again.
fn retry(program: &str, args: &[&str], envs: &[(&str, &str)]) -> Result<()> {
    let mut last = None;
    for attempt in 1..=3 {
        match exec::status(program, args, envs) {
            Ok(()) => return Ok(()),
            Err(e) => {
                if attempt < 3 {
                    eprintln!("  {program} failed, try {attempt} of 3: {e}. Retrying");
                    std::thread::sleep(std::time::Duration::from_secs(5 * attempt));
                }
                last = Some(e);
            }
        }
    }
    Err(last.unwrap_or_else(|| anyhow::anyhow!("{program} did not run")))
}

/// One value of `stringData`, whose key can hold a dot.
pub fn string_data(secret: &str, key: &str) -> Result<String> {
    let docs = tabkit_core::yaml::load(secret)?;
    let value = docs.first().and_then(|doc| {
        let data = tabkit_core::yaml::pairs(doc)
            .find(|(k, _)| tabkit_core::yaml::string(k) == Some("stringData"))?
            .1;
        tabkit_core::yaml::pairs(data)
            .find(|(k, _)| tabkit_core::yaml::string(k) == Some(key))
            .and_then(|(_, v)| tabkit_core::yaml::text(v))
    });
    match value {
        Some(value) if !value.is_empty() => Ok(value),
        _ => bail!("the signing secret has no {key}"),
    }
}

/// Every key and value of `stringData`.
pub fn all_string_data(secret: &str) -> Result<Vec<(String, String)>> {
    use tabkit_core::yaml;
    let docs = yaml::load(secret)?;
    let data = docs
        .first()
        .and_then(|doc| yaml::pairs(doc).find(|(k, _)| yaml::string(k) == Some("stringData")))
        .map(|(_, v)| v);
    Ok(data
        .into_iter()
        .flat_map(yaml::pairs)
        .filter_map(|(k, v)| Some((yaml::text(k)?, yaml::text(v)?)))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tag_is_refused_before_any_tool_runs() {
        let error = run(&["ghcr.io/a/b:1".to_string()]).unwrap_err().to_string();
        assert!(error.contains("refusing to sign a tag"));
    }

    #[test]
    fn a_signature_names_no_log_and_no_timestamp_authority() {
        let config: serde_json::Value = serde_json::from_str(SIGNING_CONFIG).unwrap();
        assert_eq!(config["rekorTlogConfig"], json!({}));
        assert_eq!(config["tsaConfig"], json!({}));
        for service in ["caUrls", "oidcUrls", "rekorTlogUrls", "tsaUrls"] {
            assert!(config.get(service).is_none(), "{service} names a service");
        }
        let args = cosign(&["sign"], "c.json", "k.key", "r.io/a@sha256:1");
        assert_eq!(
            args,
            [
                "sign",
                "--yes",
                "--signing-config",
                "c.json",
                "--key",
                "k.key",
                "r.io/a@sha256:1"
            ]
        );
    }

    #[test]
    fn reads_a_key_with_a_dot() {
        let secret = "stringData:\n  cosign.key: |\n    PRIVATE\n  COSIGN_PASSWORD: pw\n";
        assert_eq!(string_data(secret, "cosign.key").unwrap().trim(), "PRIVATE");
        assert_eq!(string_data(secret, "COSIGN_PASSWORD").unwrap(), "pw");
        assert!(string_data(secret, "missing").is_err());
    }

    #[test]
    fn names_the_service_of_an_image() {
        assert_eq!(service("r.io/p/orders-server@sha256:abc"), "orders-server");
    }

    #[test]
    fn the_private_folder_is_removed() {
        let path = {
            let work = Work::new().unwrap();
            assert_eq!(
                fs::metadata(&work.0).unwrap().permissions().mode() & 0o777,
                0o700
            );
            work.0.clone()
        };
        assert!(!path.exists());
    }
}
