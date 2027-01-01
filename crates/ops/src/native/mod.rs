//! The commands that moved from shell to Rust. Each one keeps its name, arguments, environment, and output.

// A command is one ordered procedure of tool calls, and splitting it would only hide the order.
#![allow(
    clippy::too_many_lines,
    clippy::similar_names,
    clippy::items_after_statements
)]

pub mod allowlist;
pub mod audit;
mod buildx;
pub mod bundle;
pub mod ci;
pub mod cluster;
pub mod cluster_argo;
pub mod cluster_diag;
pub mod cluster_images;
pub mod deploy;
pub mod devloop;
pub mod egress;
pub mod exec;
pub mod files;
pub mod forge;
pub mod forgeops;
pub mod generate;
pub mod health;
pub mod inner;
mod integration;
pub mod links;
pub mod lint;
pub mod loki;
pub mod project;
pub mod promote;
pub mod prune;
pub mod release;
pub mod secrets;
pub mod sign;
pub mod supply;
pub mod values;

use anyhow::{Context, Result, bail};

/// The host of both local tiers: `DOMAIN`, or `dev.localtest.me`. The local values of the project name the same host.
pub fn domain() -> String {
    std::env::var("DOMAIN")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "dev.localtest.me".to_string())
}

/// The commands that this module runs in place of an embedded script.
pub const COMMANDS: &[&str] = &[
    "act-local",
    "argo",
    "argocd-bootstrap",
    "auth-token",
    "bootstrap",
    "bundle",
    "ci-affected-adversarial",
    "ci-affected-matrix",
    "ci-build-context",
    "ci-build-images",
    "ci-design-preview",
    "ci-e2e-gate",
    "ci-master-green",
    "ci-gen",
    "ci-lighthouse-gate",
    "ci-nightly-gate",
    "ci-preview",
    "ci-prune-registry",
    "ci-push-promotion",
    "ci-release-info",
    "ci-release-pr",
    "ci-release-publish",
    "ci-renovate",
    "ci-sign",
    "ci-stage-budget",
    "ci-stage-report",
    "ci-stage-start",
    "cluster",
    "commit-links",
    "db-migrate",
    "dev-frontend",
    "dns",
    "e2e",
    "e2e-flaky",
    "egress",
    "env-ensure",
    "forge-apply",
    "forge-ci-user",
    "forge-sprint",
    "format-shell",
    "frontend-sourcemaps",
    "gen-admin",
    "gen-image-allowlist",
    "gen-openapi",
    "gen-openapi-public",
    "gen-sqlc",
    "image-audit",
    "image-digest",
    "lighthouse-stack",
    "lint-api-breaking",
    "lint-etcd-addresses",
    "lint-openapi",
    "lint-secrets",
    "lint-shell",
    "lint-sql",
    "native",
    "new-service",
    "nix-hashes",
    "ops-grant",
    "perf-rederive",
    "platform-deploy",
    "populate-zot",
    "privacy",
    "promote-dev-staging",
    "promote-prod",
    "promote-verify",
    "release",
    "rotate-local-age-key",
    "scan",
    "secrets-age",
    "secrets-cosign",
    "secrets-gpg",
    "secrets-updatekeys",
    "service-deploy",
    "supply-chain-inventory",
    "test-alerts",
    "test-integration",
];

/// Runs one native command from the root of the repository of the caller.
pub fn run(name: &str, args: &[String]) -> Result<()> {
    // This command works on the folder of the caller, because a service `.env` lives there.
    if name == "env-ensure" {
        return project::env_ensure();
    }
    enter_root()?;
    match name {
        "argo" => deploy::argo(args),
        "argocd-bootstrap" => deploy::argocd_bootstrap(args),
        "auth-token" => devloop::auth_token(args),
        "bundle" => bundle::run(args),
        "ci-preview" => deploy::ci_preview(args),
        "cluster" => cluster::run(args),
        "commit-links" => links::run(args),
        "dev-frontend" => devloop::dev_frontend(),
        "egress" => egress::run(args),
        "lighthouse-stack" => devloop::lighthouse_stack(args),
        "native" => inner::run(args),
        "ops-grant" => devloop::ops_grant(args),
        "platform-deploy" => {
            let chart = args.first().context("usage: just cluster-add <chart>")?;
            deploy::platform_deploy(&cluster::Cluster::local()?, chart)
        }
        "populate-zot" => deploy::populate_zot(&cluster::Cluster::local()?),
        "privacy" => devloop::privacy(args),
        "service-deploy" => {
            let service = args.first().context("usage: just cluster-add <svc>")?;
            deploy::service_deploy(&cluster::Cluster::local()?, service, &mut Vec::new())
        }
        "bootstrap" => secrets::bootstrap(),
        "forge-apply" => forgeops::apply(),
        "forge-ci-user" => forgeops::ci_user(),
        "forge-sprint" => forgeops::sprint(),
        "rotate-local-age-key" => secrets::rotate_local(args),
        "secrets-age" => secrets::age(),
        "secrets-cosign" => secrets::cosign(),
        "secrets-gpg" => secrets::gpg(),
        "secrets-updatekeys" => secrets::update_keys(),
        "supply-chain-inventory" => supply::inventory(),
        "act-local" => release::act_local(args),
        "ci-affected-adversarial" => ci::affected_adversarial(),
        "ci-affected-matrix" => ci::affected_matrix(),
        "ci-build-images" => ci::build_images(args),
        "ci-design-preview" => ci::design_preview(args),
        "ci-e2e-gate" => ci::e2e_gate(),
        "ci-master-green" => health::master_green(),
        "ci-stage-budget" => health::stage_budget(args),
        "ci-stage-report" => health::stage_report(args),
        "ci-stage-start" => health::stage_start(),
        "e2e-flaky" => health::flaky_report(args),
        "ci-lighthouse-gate" => ci::lighthouse_gate(),
        "ci-nightly-gate" => ci::nightly_gate(),
        "ci-push-promotion" => ci::push_promotion(),
        "ci-release-pr" => ci::release_pr(),
        "ci-release-publish" => ci::release_publish(),
        "ci-renovate" => ci::renovate(),
        "dns" => release::dns(args),
        "frontend-sourcemaps" => release::frontend_sourcemaps(args),
        "image-digest" => ci::image_digest(args),
        "promote-verify" => ci::promote_verify(),
        "release" => release::release(),
        "scan" => release::scan(args),
        "ci-build-context" => project::ci_build_context(args),
        "ci-gen" => generate::ci_gen(),
        "ci-release-info" => project::ci_release_info(),
        "db-migrate" => project::db_migrate(),
        "e2e" => project::e2e(args),
        "format-shell" => lint::format_shell(),
        "gen-admin" => generate::gen_admin(),
        "gen-openapi" => generate::gen_openapi(),
        "gen-openapi-public" => generate::gen_openapi_public(),
        "gen-sqlc" => generate::gen_sqlc(),
        "lint-api-breaking" => lint::lint_api_breaking(),
        "lint-etcd-addresses" => lint::lint_etcd_addresses(),
        "lint-openapi" => lint::lint_openapi(),
        "lint-secrets" => lint::lint_secrets(),
        "lint-shell" => lint::lint_shell(),
        "lint-sql" => lint::lint_sql(),
        "new-service" => project::new_service(args),
        "nix-hashes" => generate::nix_hashes(),
        "perf-rederive" => generate::perf_rederive(),
        "test-alerts" => lint::test_alerts(),
        "test-integration" => integration::run(args),
        "ci-prune-registry" => prune::run(),
        "ci-sign" => sign::run(args),
        "gen-image-allowlist" => allowlist::run(args),
        "image-audit" => audit::run(args),
        "promote-dev-staging" => promote::dev_staging(&promote::Docker),
        "promote-prod" => promote::prod(&promote::Docker),
        _ => bail!("no native command `{name}`"),
    }
}

fn enter_root() -> Result<()> {
    let root = match std::env::var("TABKIT_ROOT") {
        Ok(root) if !root.is_empty() => root,
        _ => exec::output("git", &["rev-parse", "--show-toplevel"])
            .unwrap_or_else(|_| ".".to_string()),
    };
    std::env::set_current_dir(root.trim()).context("cannot enter the repository root")
}

pub fn step(message: &str) {
    println!("→ {message}");
}

pub fn ok(message: &str) {
    println!("✓ {message}");
}

pub fn detail(message: &str) {
    println!("  {message}");
}

pub fn warn(message: &str) {
    eprintln!("⚠ {message}");
}

/// The value of a required environment variable.
pub fn required(name: &str, message: &str) -> Result<String> {
    match std::env::var(name) {
        Ok(value) if !value.is_empty() => Ok(value),
        _ => bail!("{message}"),
    }
}
