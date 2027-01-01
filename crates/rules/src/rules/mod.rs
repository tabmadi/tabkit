//! The rules, grouped by what they read. Each rule ID is `<group>/<name>`, and `disable` in `tabkit.toml` takes
//! either form.

mod adr;
mod chars;
mod comment;
mod docs;
mod drift;
mod e2e;
mod frontend;
pub mod golang;
mod kube;
mod messages;
mod money;
mod pins;
mod platform;
mod prose;
mod registers;
mod requirement;
mod services;
mod standing;
mod workaround;
mod workflow;

use std::collections::BTreeMap;

use anyhow::{Result, bail};

use crate::r#gen::GENERATORS;
use tabkit_core::config::{Config, Paths};
use tabkit_core::finding::Finding;
use tabkit_core::markdown::{self, Doc};
use tabkit_core::repo::Repo;

/// Every rule, with what it enforces. `tabkit rules` prints this table.
pub const RULES: &[(&str, &str)] = &[
    (
        "simple/semicolon",
        "Prose has no semicolon. Write two sentences, or use a colon",
    ),
    (
        "simple/parentheses",
        "Prose has no parentheses. An aside is its own sentence",
    ),
    ("simple/question", "Prose has no question. Write the answer"),
    ("simple/exclamation", "Prose has no exclamation mark"),
    ("simple/ampersand", "Prose writes `and`, not `&`"),
    (
        "simple/quote",
        "Prose has no quote marks. Literal text is in backticks",
    ),
    ("simple/dash", "Prose has no dash between words"),
    ("simple/slash", "Prose writes `or` or `and`, not a slash"),
    ("simple/emoji", "Prose has no emoji"),
    ("simple/contraction", "Prose has no contractions"),
    (
        "simple/latin",
        "Prose has no Latin abbreviations such as `e.g.`",
    ),
    (
        "simple/complex-word",
        "Prose uses the common word, such as `use` for `utilize`",
    ),
    ("simple/sentence-length", "A sentence has at most 25 words"),
    (
        "construct/intensifier",
        "No intensifiers such as `very` or `just`",
    ),
    ("construct/hedge", "No hedges such as `basically`"),
    (
        "construct/meta-commentary",
        "No introductions such as `note that`",
    ),
    (
        "construct/status",
        "A document states no implementation status such as `not yet`",
    ),
    (
        "construct/chronology",
        "A text states what is true now, not how it came to be",
    ),
    (
        "construct/planned-work",
        "A document holds no `TODO` or follow-up list",
    ),
    ("construct/dated-heading", "A heading has no year"),
    (
        "char/banned",
        "No em dash, en dash, ellipsis, or curly quote in any text file",
    ),
    ("comment/length", "A comment block has at most three lines"),
    ("comment/paragraphs", "A comment block is one paragraph"),
    ("comment/commented-out-code", "No commented-out code"),
    (
        "comment/changelog",
        "No author, date, or changelog comments",
    ),
    ("comment/banner", "No decorative banners"),
    ("comment/todo", "A `TODO` cites an ADR or an issue"),
    (
        "comment/echo-doc",
        "A doc comment states a fact the signature cannot",
    ),
    ("adr/header", "An ADR header has every configured field"),
    ("adr/decides", "The Decides line is one sentence"),
    (
        "adr/decides-list",
        "The Decides line states a decision, not a list of contents",
    ),
    (
        "adr/index",
        "Every ADR has an index row, and every index row has an ADR",
    ),
    (
        "adr/index-decides",
        "The index row repeats the Decides line",
    ),
    (
        "adr/reference",
        "Every `ADR-NNNN` names an ADR file or a reserved number",
    ),
    ("adr/related", "Every ADR in the Related header exists"),
    (
        "adr/related-exact",
        "The Related header lists each ADR that the body cites, once, and no other",
    ),
    (
        "adr/registry",
        "An ADR below 1000 has the number and slug of its topic in the ADR register",
    ),
    (
        "adr/sections",
        "ADR sections keep the configured order and end with Rules",
    ),
    (
        "docs/genre",
        "A document under docs/ sits in a genre directory",
    ),
    (
        "docs/root",
        "The docs/ root holds only the configured entry documents and registries",
    ),
    (
        "docs/filename",
        "No two documents under docs/ share a filename",
    ),
    (
        "docs/single-file-dir",
        "No directory under docs/ holds a single file",
    ),
    (
        "docs/untracked-link",
        "No link points to a file that git does not track",
    ),
    (
        "docs/security-standing",
        "The security standing has the standard rows and columns, and an allowed value in every cell",
    ),
    (
        "docs/duplicate-paragraph",
        "A document states each paragraph once",
    ),
    (
        "docs/research-date",
        "A research note carries the `As of` date of its observation",
    ),
    (
        "docs/forbidden-link",
        "No link goes from the configured documents to a forbidden target",
    ),
    (
        "requirement/prefix",
        "A requirements file declares its own unique prefix of two to four capital letters",
    ),
    (
        "requirement/row",
        "A requirement is one table row: an ID with the prefix of the file, then one sentence",
    ),
    (
        "requirement/ears",
        "A requirement opens with an EARS keyword: The, When, While, If, or Where",
    ),
    (
        "requirement/empty",
        "A requirements file holds a requirement",
    ),
    (
        "requirement/untested",
        "Every requirement has a test that cites its ID",
    ),
    (
        "requirement/unknown",
        "Every ID that a test cites names a requirement",
    ),
    (
        "annotation/task",
        "A `(CI: <task>)` annotation names a recipe in `justfile`",
    ),
    (
        "adr/adoption-components",
        "Every component in the adoption document is in the inventory",
    ),
    (
        "adr/deferral-register",
        "An ADR that states a deferral has a row in the register",
    ),
    (
        "adr/tool-register",
        "The tool register and the comparison in each owning ADR agree",
    ),
    (
        "docs/stack-table",
        "The README stack table never presents an option that its ADR rejects",
    ),
    (
        "docs/principles",
        "The principles of the README and the foundations ADR agree with the ADR verdicts",
    ),
    (
        "docs/headcount",
        "A document states capacity as obligations, not as a number of people",
    ),
    (
        "e2e/quarantine-issue",
        "A quarantined end-to-end test names the issue that tracks its fix",
    ),
    (
        "frontend/message-parity",
        "Every message catalogue holds the same keys",
    ),
    (
        "frontend/logical-property",
        "A layout class uses its direction-neutral form",
    ),
    (
        "frontend/contrast",
        "Design tokens meet WCAG 2.2 AA contrast",
    ),
    (
        "frontend/fixture",
        "A frontend fixture is typed against a generated SDK",
    ),
    (
        "sql/pii-tag",
        "A column that holds personal data by its name has a `pii:` tag",
    ),
    (
        "alert/runbook",
        "Every alert names a runbook that exists in this repo",
    ),
    (
        "alert/description",
        "Every alert has a description annotation",
    ),
    (
        "alert/severity",
        "Every alert has an allowed severity, and a dead man's switch exists",
    ),
    (
        "api/audience",
        "The audience of each operation matches the edge exposure of its service",
    ),
    (
        "api/prefixes",
        "Each resource prefix of the API belongs to one service, and spec and routes agree",
    ),
    (
        "api/version-header",
        "Each operation on the edge declares the Api-Version header",
    ),
    (
        "edge/api-wildcard",
        "An edge rule lists its resources and has no bare wildcard after /api/",
    ),
    (
        "edge/authorizer",
        "An ops dashboard rule authorizes through remote_json",
    ),
    (
        "naming/resource",
        "Resource names follow project, env, role, and an optional ordinal",
    ),
    (
        "helm/dependency-fallback",
        "`helm dependency build` falls back to `update`",
    ),
    (
        "helm/app-version",
        "The appVersion of a chart names the release it deploys",
    ),
    (
        "project/identity",
        "A project no longer carries the identity of its source",
    ),
    (
        "edge/auth-inline",
        "Auth config has one home, and the frontend has one auth path",
    ),
    (
        "edge/l7-routes",
        "A route allowlist uses only cluster operations",
    ),
    (
        "edge/strip-headers",
        "A forward-auth route strips identity headers first",
    ),
    (
        "gitops/env-scope",
        "A bootstrap directory names only its own environment",
    ),
    (
        "gitops/parity",
        "A deployed values key exists locally or has a listed reason",
    ),
    (
        "service/ports",
        "Each service binds its own registered local port",
    ),
    (
        "service/contract",
        "Every service provides the same artifacts",
    ),
    (
        "service/databases",
        "A service that owns a schema has its database and access",
    ),
    (
        "service/workspace-copies",
        "Every workspace member is copied into the image build",
    ),
    ("service/node-scope", "Bun installs every workspace"),
    (
        "go/call-args",
        "A call has its arguments on one line, or one on each line",
    ),
    (
        "go/activity-register",
        "A worker registers every activity that its workflows name",
    ),
    (
        "go/service-deps",
        "A service entrypoint declares what its code uses",
    ),
    (
        "go/authz-dual-write",
        "A service writes an authorization tuple only from an activity",
    ),
    (
        "go/one-module",
        "A repository with a root go.mod holds no other go.mod",
    ),
    (
        "money/spec",
        "A monetary property of a spec is the shared money component",
    ),
    (
        "money/no-float",
        "A monetary Go value is never a float or minor units",
    ),
    (
        "money/typescript",
        "A monetary TypeScript value is never a number",
    ),
    (
        "kube/resource-governance",
        "Rendered workloads fit the limit ranges and quotas of their namespaces",
    ),
    (
        "comment/workaround",
        "A workaround names the pin it matches or a recent check date, and a retest",
    ),
    (
        "workflow/thin",
        "A workflow step calls a `just` recipe and holds no pipeline logic",
    ),
    (
        "workflow/runner-label",
        "Every `runs-on` label is offered by the runner config of the repository",
    ),
    (
        "image/floating-tag",
        "An image reference does not use a floating tag",
    ),
    (
        "image/unpinned-action",
        "A workflow action does not follow a branch",
    ),
    (
        "image/action-version",
        "A workflow action pinned by SHA names its version in a comment",
    ),
    (
        "image/digest-pin",
        "A production values file pins each tagged image by digest",
    ),
    (
        "script/log-vocabulary",
        "A script prints status through its log library",
    ),
    (
        "version/sync",
        "`flake.nix` and the language file name the same version line",
    ),
    (
        "just/doc-comment",
        "Every public `just` recipe has a doc comment",
    ),
];

pub struct Ctx<'a> {
    pub repo: &'a Repo,
    pub cfg: &'a Config,
    /// Every Markdown file a rule may read, parsed once.
    pub docs: BTreeMap<&'a str, Doc>,
    /// The files no rule reads: excluded, adopted verbatim, or a lockfile.
    pub skipped: Paths,
}

impl Ctx<'_> {
    /// The globs of a rule's path key, or its defaults.
    pub fn paths(&self, rule: &str, key: &str, default: &[&str]) -> Result<Paths> {
        Paths::new(&self.cfg.option_strings(rule, key, default)?)
    }

    /// The files a rule reads, in order.
    pub fn files(&self) -> impl Iterator<Item = &str> {
        self.repo
            .files
            .iter()
            .map(String::as_str)
            .filter(|f| !self.skipped.matches(f))
    }
}

/// Runs every enabled rule and returns the findings, sorted, with the allowed lines removed.
pub fn run(repo: &Repo, cfg: &Config) -> Result<Vec<Finding>> {
    let mut skipped: Vec<String> = cfg.exclude.clone();
    skipped.extend(cfg.prose.verbatim.iter().cloned());
    skipped.extend(["**/*.lock", "**/go.sum", "**/package-lock.json"].map(String::from));
    let excluded = Paths::new(&cfg.exclude)?;
    let mut ctx = Ctx {
        repo,
        cfg,
        docs: BTreeMap::new(),
        skipped: Paths::new(&skipped)?,
    };
    for f in repo
        .files
        .iter()
        .filter(|f| f.ends_with(".md") && !excluded.matches(f))
    {
        if let Some(text) = repo.read(f) {
            ctx.docs.insert(f.as_str(), markdown::parse(f, &text));
        }
    }
    let mut found = Vec::new();
    found.extend(prose::check(&ctx)?);
    found.extend(chars::check(&ctx));
    found.extend(comment::check(&ctx)?);
    found.extend(adr::check(&ctx));
    found.extend(docs::check(&ctx)?);
    found.extend(messages::check(&ctx)?);
    found.extend(requirement::check(&ctx)?);
    found.extend(workaround::check(&ctx));
    found.extend(workflow::check(&ctx)?);
    found.extend(pins::check(&ctx)?);
    found.extend(registers::check(&ctx)?);
    found.extend(standing::check(&ctx)?);
    found.extend(drift::check(&ctx)?);
    found.extend(e2e::check(&ctx));
    found.extend(frontend::check(&ctx)?);
    found.extend(platform::check(&ctx)?);
    found.extend(services::check(&ctx)?);
    found.extend(golang::check(&ctx)?);
    found.extend(money::check(&ctx)?);
    found.extend(kube::check(&ctx)?);
    found.retain(|f| cfg.enabled(f.rule) && !allowed(&ctx, f));
    for f in &mut found {
        f.cite = cfg.cite(f.rule).map(str::to_owned);
    }
    found.sort();
    found.dedup();
    Ok(found)
}

/// Refuses a `[rules]` key that names no rule, generator, or group, so a typo never drops a citation.
pub fn validate(cfg: &Config) -> Result<()> {
    let ids = || {
        RULES
            .iter()
            .map(|(id, _)| *id)
            .chain(GENERATORS.iter().map(|g| g.id))
    };
    for key in cfg.rules.keys() {
        let known = key == "gen"
            || key == crate::affected::ID
            || ids().any(|id| id == key || id.split('/').next() == Some(key.as_str()));
        if !known {
            bail!("`[rules.{key}]` names no rule or group. `tabkit rules` lists them");
        }
    }
    Ok(())
}

/// Refuses a `--only` name that matches no rule, so a typo never passes a gate that checked nothing.
pub fn validate_names(names: &[String]) -> Result<()> {
    for name in names {
        let known = RULES
            .iter()
            .any(|(id, _)| id == name || id.split('/').next() == Some(name.as_str()));
        if !known {
            bail!("`{name}` names no rule or group. `tabkit rules` lists them");
        }
    }
    Ok(())
}

/// A line that carries `tabkit:allow` opts out of every rule.
fn allowed(ctx: &Ctx<'_>, f: &Finding) -> bool {
    if let Some(doc) = ctx.docs.get(f.path.as_str()) {
        return doc.allowed.contains(&f.line);
    }
    f.line > 0
        && ctx.repo.read(&f.path).is_some_and(|t| {
            t.lines()
                .nth(f.line - 1)
                .is_some_and(|l| l.contains("tabkit:allow"))
        })
}
