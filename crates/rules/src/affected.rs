//! `tabkit affected`: the JSON manifest of the services, apps, and libraries that a diff touches, for CI. It also
//! says whether the diff touches an integration-point path, which selects the cluster smoke suite.

use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail};
use serde::Serialize;

use tabkit_core::config::Config;

/// The `[rules]` key of this command.
pub const ID: &str = "affected";

#[derive(Debug, Default, PartialEq, Serialize)]
pub struct Manifest {
    global: bool,
    services: Vec<String>,
    apps: Vec<String>,
    libs: Vec<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    reason: String,
    /// The diff touches an integration-point path, so CI runs the cluster smoke suite.
    smoke: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    smoke_reason: String,
}

/// One row of the integration-point table: the paths, the integration point behind them, and the test that owns it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SmokeRow {
    pub paths: Vec<String>,
    pub point: String,
    pub test: String,
}

/// The `[[rules.affected.smoke]]` rows of the config. A repo without them selects the smoke suite by no path.
pub fn smoke_rows(cfg: &Config) -> Result<Vec<SmokeRow>> {
    let Some(value) = cfg.rules.get(ID).and_then(|r| r.options.get("smoke")) else {
        return Ok(Vec::new());
    };
    let items = value
        .as_array()
        .context("`smoke` of `affected` is not a list of tables")?;
    items
        .iter()
        .enumerate()
        .map(|(i, item)| {
            let table = item
                .as_table()
                .with_context(|| format!("`smoke[{i}]` of `affected` is not a table"))?;
            let text = |key: &str| {
                table
                    .get(key)
                    .and_then(toml::Value::as_str)
                    .filter(|v| !v.is_empty())
                    .map(str::to_owned)
                    .with_context(|| format!("`smoke[{i}].{key}` of `affected` is not a string"))
            };
            let paths = table
                .get("paths")
                .and_then(toml::Value::as_array)
                .and_then(|list| {
                    list.iter()
                        .map(|v| v.as_str().map(str::to_owned))
                        .collect::<Option<Vec<_>>>()
                })
                .filter(|list| !list.is_empty())
                .with_context(|| {
                    format!("`smoke[{i}].paths` of `affected` is not a list of strings")
                })?;
            Ok(SmokeRow {
                paths,
                point: text("point")?,
                test: text("test")?,
            })
        })
        .collect()
}

/// The paths that decide a global build.
struct Triggers {
    files: Vec<String>,
    prefixes: Vec<String>,
    /// The integration-point paths: a file, or a directory that ends in `/`.
    smoke: Vec<String>,
}

pub fn run(root: &Path, cfg: &Config, base: &str, all: bool, runtime: bool) -> Result<String> {
    let triggers = Triggers {
        files: cfg.option_strings(
            ID,
            "global-files",
            &[
                "go.mod",
                "go.sum",
                "package.json",
                "bun.lock",
                "bun.nix",
                "flake.nix",
                "flake.lock",
            ],
        )?,
        prefixes: cfg.option_strings(ID, "global-prefixes", &["infra/", ".github/"])?,
        smoke: smoke_rows(cfg)?
            .into_iter()
            .flat_map(|row| row.paths)
            .collect(),
    };
    let ignored = cfg.option_strings(ID, "runtime-ignore", &[".github/", ".forgejo/"])?;
    let mut files = changed_files(root, base)?;
    if runtime {
        files.retain(|f| !ignored.iter().any(|p| f.starts_with(p.as_str())));
    }
    let manifest = classify(&files, all, &triggers);
    Ok(serde_json::to_string_pretty(&manifest)? + "\n")
}

fn changed_files(root: &Path, base: &str) -> Result<Vec<String>> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["diff", "--name-only", &format!("{base}...HEAD")])
        .output()?;
    if !output.status.success() {
        bail!(
            "git diff failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect())
}

fn classify(files: &[String], all: bool, triggers: &Triggers) -> Manifest {
    if all {
        return Manifest {
            global: true,
            reason: "--all flag".to_owned(),
            smoke: true,
            smoke_reason: "--all flag".to_owned(),
            ..Manifest::default()
        };
    }
    let smoke_file = files.iter().find(|file| {
        triggers.smoke.iter().any(|p| {
            if p.ends_with('/') {
                file.starts_with(p.as_str())
            } else {
                *file == p
            }
        })
    });
    let smoke = smoke_file.is_some();
    let smoke_reason =
        smoke_file.map_or_else(String::new, |f| format!("integration-point path: {f}"));
    let (mut services, mut apps, mut libs) = (BTreeSet::new(), BTreeSet::new(), BTreeSet::new());
    for file in files {
        if triggers.files.contains(file)
            || triggers
                .prefixes
                .iter()
                .any(|p| file.starts_with(p.as_str()))
        {
            return Manifest {
                global: true,
                reason: format!("global trigger: {file}"),
                smoke,
                smoke_reason,
                ..Manifest::default()
            };
        }
        let segment = |n: usize| file.split('/').nth(n).map(str::to_owned);
        if file.starts_with("services/") {
            services.extend(segment(1));
        } else if file.starts_with("apps/") {
            apps.extend(segment(1));
        } else if file.starts_with("libs/go/sdks/") || file.starts_with("libs/ts/sdks/") {
            // A client change affects the consumers of that service, so the service is marked.
            services.extend(segment(3));
        } else if file.starts_with("libs/go/") || file.starts_with("libs/ts/") {
            libs.extend(segment(2));
        }
    }
    Manifest {
        global: false,
        services: services.into_iter().collect(),
        apps: apps.into_iter().collect(),
        libs: libs.into_iter().collect(),
        reason: String::new(),
        smoke,
        smoke_reason,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn triggers() -> Triggers {
        Triggers {
            files: vec!["go.mod".to_owned()],
            prefixes: vec!["infra/".to_owned()],
            smoke: vec![
                "infra/helm/".to_owned(),
                "apps/frontend/src/proxy.ts".to_owned(),
            ],
        }
    }

    fn files(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn paths_map_to_scopes() {
        let m = classify(
            &files(&[
                "services/orders/main.go",
                "apps/frontend/a.ts",
                "libs/go/sdks/billing/client.go",
                "libs/ts/money/a.ts",
                "docs/a.md",
            ]),
            false,
            &triggers(),
        );
        assert_eq!(m.services, ["billing", "orders"]);
        assert_eq!(m.apps, ["frontend"]);
        assert_eq!(m.libs, ["money"]);
        assert!(!m.global);
    }

    #[test]
    fn a_global_trigger_clears_the_scopes() {
        let m = classify(
            &files(&["services/orders/a.go", "infra/x.yaml"]),
            false,
            &triggers(),
        );
        assert!(m.global);
        assert_eq!(m.reason, "global trigger: infra/x.yaml");
        assert_eq!(m.services, Vec::<String>::new());
    }

    #[test]
    fn an_integration_point_path_selects_the_smoke_suite() {
        let m = classify(&files(&["apps/frontend/src/proxy.ts"]), false, &triggers());
        assert!(m.smoke);
        assert_eq!(
            m.smoke_reason,
            "integration-point path: apps/frontend/src/proxy.ts"
        );
        assert_eq!(m.apps, ["frontend"]);
    }

    #[test]
    fn a_file_path_matches_only_itself() {
        let m = classify(
            &files(&["apps/frontend/src/proxy.ts.bak", "apps/frontend/a.ts"]),
            false,
            &triggers(),
        );
        assert!(!m.smoke);
    }

    #[test]
    fn a_global_trigger_keeps_the_smoke_selection() {
        let m = classify(&files(&["infra/helm/a.yaml"]), false, &triggers());
        assert!(m.global);
        assert!(m.smoke);
    }

    #[test]
    fn a_path_outside_the_table_selects_no_smoke() {
        let m = classify(
            &files(&["services/orders/a.go", "docs/a.md"]),
            false,
            &triggers(),
        );
        assert!(!m.smoke);
        assert_eq!(m.smoke_reason, "");
    }

    #[test]
    fn smoke_rows_read_the_config() {
        let cfg: Config = toml::from_str(
            r#"
[[rules.affected.smoke]]
paths = ["infra/helm/"]
point = "a chart"
test = "test/e2e/a.spec.ts"
"#,
        )
        .unwrap();
        assert_eq!(
            smoke_rows(&cfg).unwrap(),
            [SmokeRow {
                paths: vec!["infra/helm/".to_owned()],
                point: "a chart".to_owned(),
                test: "test/e2e/a.spec.ts".to_owned(),
            }]
        );
        let bad: Config =
            toml::from_str("[[rules.affected.smoke]]\npaths = []\npoint = \"a\"\ntest = \"b\"\n")
                .unwrap();
        assert!(smoke_rows(&bad).is_err());
    }

    #[test]
    fn all_forces_global() {
        assert_eq!(classify(&[], true, &triggers()).reason, "--all flag");
    }

    #[test]
    fn the_json_shape_is_stable() {
        let text = serde_json::to_string(&classify(&[], false, &triggers())).unwrap();
        assert_eq!(
            text,
            r#"{"global":false,"services":[],"apps":[],"libs":[],"smoke":false}"#
        );
    }
}
