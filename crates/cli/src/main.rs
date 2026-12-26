//! tabkit: opinionated checks and generators that read a repository's files.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use tabkit_core::{config, repo};
use tabkit_rules::{affected, r#gen, rules, template_drift};

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Check a repository and print every finding.
    Check {
        /// The repository root.
        #[arg(default_value = ".")]
        root: PathBuf,
        /// A config file other than `<root>/.config/tabkit.toml`.
        #[arg(long)]
        config: Option<PathBuf>,
        /// Run only these rule IDs or groups. The flag repeats, and it takes a comma-separated list.
        #[arg(long, value_delimiter = ',')]
        only: Vec<String>,
    },
    /// Print every rule ID and what it enforces.
    Rules,
    /// Apply the safe fixes of the rules that have one.
    Fix {
        /// The repository root.
        #[arg(default_value = ".")]
        root: PathBuf,
        /// A config file other than `<root>/.config/tabkit.toml`.
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Print the JSON manifest of what the diff against a base ref touches.
    Affected {
        /// The git ref to diff against, through the merge base.
        #[arg(long, default_value = "origin/master")]
        base: String,
        /// Report a global change, whatever the diff holds.
        #[arg(long)]
        all: bool,
        /// Ignore the paths that only build and check the repository.
        #[arg(long)]
        runtime: bool,
        /// The repository root.
        #[arg(long, default_value = ".")]
        root: PathBuf,
        /// A config file other than `<root>/.config/tabkit.toml`.
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Write the generated files, or compare them with `--check`.
    Gen {
        /// The generators to run. Without a name, every enabled generator runs.
        names: Vec<String>,
        /// Write nothing, and fail when a generated file differs.
        #[arg(long)]
        check: bool,
        /// Print every generator and what it writes.
        #[arg(long)]
        list: bool,
        /// The repository root.
        #[arg(long, default_value = ".")]
        root: PathBuf,
        /// A config file other than `<root>/.config/tabkit.toml`.
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Compare every file of a project with every version in the history of its template.
    TemplateDrift {
        /// The template commit to compare with. Without it, the pin of `flake.lock`.
        #[arg(long)]
        to: Option<String>,
        /// A git clone of the template with its history. Without it, the template is fetched into the cache.
        #[arg(long)]
        source: Option<PathBuf>,
        /// A value that the project uses in place of a template value, as `TEMPLATE=PROJECT`. The flag repeats.
        #[arg(long = "name", value_parser = pair)]
        names: Vec<(String, String)>,
        /// A path prefix that the project uses in place of a template prefix, as `TEMPLATE=PROJECT`. The flag repeats.
        #[arg(long = "path", value_parser = pair)]
        paths: Vec<(String, String)>,
        /// A template path or folder that the project decides on its own. The flag repeats.
        #[arg(long)]
        keep: Vec<String>,
        /// Print the full result as JSON.
        #[arg(long)]
        json: bool,
        /// The project root.
        #[arg(long, default_value = ".")]
        root: PathBuf,
    },
}

fn pair(s: &str) -> Result<(String, String), String> {
    s.split_once('=')
        .map(|(a, b)| (a.to_owned(), b.to_owned()))
        .ok_or_else(|| format!("{s} is not TEMPLATE=PROJECT"))
}

fn main() -> ExitCode {
    match Cli::parse().command {
        Command::Rules => {
            for (id, what) in rules::RULES {
                println!("{id:<28} {what}");
            }
            ExitCode::SUCCESS
        }
        Command::Fix { root, config } => exit(fix(&root, config.as_deref())),
        Command::Affected {
            base,
            all,
            runtime,
            root,
            config,
        } => exit(print_affected(
            &root,
            config.as_deref(),
            &base,
            all,
            runtime,
        )),
        Command::Gen { list: true, .. } => {
            for g in r#gen::GENERATORS {
                println!("{:<28} {}", g.id, g.what);
            }
            ExitCode::SUCCESS
        }
        Command::Gen {
            names,
            check,
            root,
            config,
            ..
        } => exit(generate(&root, config.as_deref(), &names, check)),
        Command::TemplateDrift {
            to,
            source,
            names,
            paths,
            keep,
            json,
            root,
        } => exit(drift(
            &template_drift::Options {
                root,
                source,
                to,
                names,
                paths,
                keep,
            },
            json,
        )),
        Command::Check { root, config, only } => exit(self::check(&root, config.as_deref(), only)),
    }
}

fn exit(result: anyhow::Result<bool>) -> ExitCode {
    match result {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(e) => {
            eprintln!("✗ {e:#}");
            ExitCode::from(2)
        }
    }
}

/// Prints the full template drift report, and returns false when a template file needs a look.
fn drift(opts: &template_drift::Options, json: bool) -> anyhow::Result<bool> {
    let report = template_drift::run(opts)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print!("{}", template_drift::render(&report));
    }
    Ok(report.findings() == 0)
}

/// Applies the fix of `go/call-args` when a `[rules]` table adopts the rule.
fn fix(root: &Path, config: Option<&Path>) -> anyhow::Result<bool> {
    let cfg = config::Config::load(root, config)?;
    rules::validate(&cfg)?;
    let repo = repo::Repo::open(root)?;
    let changed = if cfg.enabled("go/call-args") {
        rules::golang::fix_call_args(&repo, &cfg)?
    } else {
        0
    };
    println!("✓ {changed} files fixed");
    Ok(true)
}

fn print_affected(
    root: &Path,
    config: Option<&Path>,
    base: &str,
    all: bool,
    runtime: bool,
) -> anyhow::Result<bool> {
    let cfg = config::Config::load(root, config)?;
    rules::validate(&cfg)?;
    print!("{}", affected::run(root, &cfg, base, all, runtime)?);
    Ok(true)
}

/// Runs the generators, and returns false when `--check` finds a file that differs.
fn generate(
    root: &Path,
    config: Option<&Path>,
    names: &[String],
    check: bool,
) -> anyhow::Result<bool> {
    let cfg = config::Config::load(root, config)?;
    rules::validate(&cfg)?;
    let repo = repo::Repo::open(root)?;
    let selected = r#gen::select(r#gen::GENERATORS, names, &cfg)?;
    let changed = r#gen::run(&repo, &cfg, &selected, check)?;
    if check && !changed.is_empty() {
        for (path, id) in &changed {
            println!("{path}: {id}: the file differs from its generated form");
        }
        eprintln!(
            "✗ {} generated files differ. Run `tabkit gen`",
            changed.len()
        );
        return Ok(false);
    }
    for (path, id) in &changed {
        println!("→ {path}: {id}");
    }
    println!("✓ {} generators ran", selected.len());
    Ok(true)
}

/// Prints the findings, and returns whether the repository passed.
fn check(root: &Path, config: Option<&Path>, only: Vec<String>) -> anyhow::Result<bool> {
    let mut cfg = config::Config::load(root, config)?;
    rules::validate(&cfg)?;
    rules::validate_names(&only)?;
    cfg.only = only;
    let repo = repo::Repo::open(root)?;
    let found = rules::run(&repo, &cfg)?;
    if found.is_empty() {
        println!("✓ {} files follow the rules", repo.files.len());
        return Ok(true);
    }
    for f in &found {
        println!("{f}");
    }
    let files = found
        .iter()
        .map(|f| f.path.as_str())
        .collect::<BTreeSet<_>>()
        .len();
    eprintln!(
        "✗ {} findings in {files} files. `tabkit rules` explains each rule",
        found.len()
    );
    Ok(false)
}
