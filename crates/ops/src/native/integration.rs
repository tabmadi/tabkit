//! `test-integration`: the Go tests behind the `integration` build tag, against a PostgreSQL that lives for one run.
//! Each `services/<name>/migrations` folder gets a migrated database, whose URL the test reads from `<NAME>_TEST_DATABASE_URL`.

use std::fs;
use std::net::TcpListener;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use super::files::TempDir;
use super::{exec, ok, step};

const TAG: &str = "//go:build integration";

/// A PostgreSQL server in a temporary folder. It stops when this value is dropped, before the folder is removed.
struct Postgres {
    data: PathBuf,
    port: u16,
    _dir: TempDir,
}

impl Postgres {
    fn start() -> Result<Self> {
        let dir = TempDir::new("postgres")?;
        let data = dir.0.join("data");
        let data_arg = data.to_string_lossy().into_owned();
        exec::output(
            "initdb",
            &[
                "--username=test",
                "--auth=trust",
                "--no-instructions",
                "--pgdata",
                &data_arg,
            ],
        )?;
        let port = free_port()?;
        let options = format!(
            "-c listen_addresses=127.0.0.1 -c port={port} -c unix_socket_directories={} -c fsync=off",
            dir.0.display()
        );
        let log = dir.0.join("postgres.log").to_string_lossy().into_owned();
        exec::output(
            "pg_ctl",
            &[
                "--wait",
                "--pgdata",
                &data_arg,
                "--log",
                &log,
                "--options",
                &options,
                "start",
            ],
        )?;
        Ok(Self {
            data,
            port,
            _dir: dir,
        })
    }

    fn url(&self, database: &str) -> String {
        format!(
            "postgres://test@127.0.0.1:{}/{database}?sslmode=disable",
            self.port
        )
    }
}

impl Drop for Postgres {
    fn drop(&mut self) {
        let data = self.data.to_string_lossy().into_owned();
        let _ = exec::output(
            "pg_ctl",
            &["--pgdata", &data, "--mode", "immediate", "stop"],
        );
    }
}

/// A port that is free now. The server binds it a moment later, so another process could take it first, which is rare.
fn free_port() -> Result<u16> {
    Ok(TcpListener::bind("127.0.0.1:0")?.local_addr()?.port())
}

/// The environment variable that holds the database URL of one service.
fn url_variable(service: &str) -> String {
    format!(
        "{}_TEST_DATABASE_URL",
        service.to_uppercase().replace('-', "_")
    )
}

/// The services with a migrations folder, sorted. `_template` is the scaffold of `new-service`, not a service.
fn migrated_services(root: &Path) -> Result<Vec<String>> {
    let mut services: Vec<String> = fs::read_dir(root.join("services"))
        .context("no services folder")?
        .filter_map(Result::ok)
        .filter(|entry| entry.path().join("migrations").is_dir())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name != "_template")
        .collect();
    services.sort();
    Ok(services)
}

/// The Go packages, as `./dir`, that hold at least one file behind the `integration` tag.
fn tagged_packages(root: &Path) -> Result<Vec<String>> {
    let mut packages = Vec::new();
    for top in ["services", "libs/go"] {
        collect(&root.join(top), root, &mut packages)?;
    }
    packages.sort();
    packages.dedup();
    Ok(packages)
}

fn collect(dir: &Path, root: &Path, packages: &mut Vec<String>) -> Result<()> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Ok(());
    };
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        let name = entry.file_name();
        if path.is_dir() {
            if name != "node_modules" && name != "_template" {
                collect(&path, root, packages)?;
            }
        } else if name.to_string_lossy().ends_with("_test.go")
            && fs::read_to_string(&path)?.lines().next() == Some(TAG)
        {
            let package = path.parent().unwrap_or(root).strip_prefix(root)?;
            packages.push(format!("./{}", package.display()));
        }
    }
    Ok(())
}

pub fn run(args: &[String]) -> Result<()> {
    let root = std::env::current_dir()?;
    let packages = tagged_packages(&root)?;
    if packages.is_empty() {
        ok("no Go test carries the integration tag");
        return Ok(());
    }
    step("starting a PostgreSQL for this run");
    let postgres = Postgres::start()?;
    let mut envs = Vec::new();
    for service in migrated_services(&root)? {
        step(&format!("migrating the database of {service}"));
        let url = postgres.url(&service);
        exec::output(
            "createdb",
            &["--maintenance-db", &postgres.url("postgres"), &service],
        )?;
        let migrations = format!("services/{service}/migrations");
        exec::output(
            "dbmate",
            &[
                "--url",
                &url,
                "--migrations-dir",
                &migrations,
                "--no-dump-schema",
                "up",
            ],
        )?;
        envs.push((url_variable(&service), url));
    }
    step(&format!(
        "running the integration tests of {} packages",
        packages.len()
    ));
    let mut go = vec!["test", "-tags", "integration", "-count=1"];
    go.extend(args.iter().map(String::as_str));
    go.extend(packages.iter().map(String::as_str));
    let env: Vec<(&str, &str)> = envs.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    if exec::status("go", &go, &env).is_err() {
        bail!("the integration tests failed");
    }
    ok("the integration tests passed");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_the_variable_of_a_service() {
        assert_eq!(url_variable("console"), "CONSOLE_TEST_DATABASE_URL");
        assert_eq!(url_variable("user-events"), "USER_EVENTS_TEST_DATABASE_URL");
    }

    #[test]
    fn finds_the_tagged_packages_and_the_migrated_services() {
        let dir = TempDir::new("integration-test").unwrap();
        let root = &dir.0;
        for path in [
            "services/orders/migrations",
            "services/_template/migrations",
            "services/orders/internal/store",
        ] {
            fs::create_dir_all(root.join(path)).unwrap();
        }
        fs::write(
            root.join("services/orders/internal/store/a_test.go"),
            format!("{TAG}\n\npackage store\n"),
        )
        .unwrap();
        fs::write(
            root.join("services/orders/internal/store/b_test.go"),
            "package store\n",
        )
        .unwrap();
        assert_eq!(migrated_services(root).unwrap(), ["orders"]);
        assert_eq!(
            tagged_packages(root).unwrap(),
            ["./services/orders/internal/store"]
        );
    }
}
