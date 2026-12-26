//! The full drift check of a project against the whole history of its template, per ADR-2500. It matches each file
//! with every version that the template ever had, so a pin that names the wrong commit cannot hide a missed change.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::rc::Rc;

use anyhow::{Context, Result, bail};
use regex::bytes::Regex;
use serde::Serialize;

/// What a run compares, and the choices of the project that the template cannot know.
pub struct Options {
    /// The project root.
    pub root: PathBuf,
    /// A git clone of the template with its history. Without it, the run fetches the template into the cache.
    pub source: Option<PathBuf>,
    /// The template commit to compare with. Without it, the pin of `flake.lock`.
    pub to: Option<String>,
    /// Each template value and the project value that replaced it.
    pub names: Vec<(String, String)>,
    /// Each template path prefix and the project prefix that replaced it.
    pub paths: Vec<(String, String)>,
    /// The template paths and folders that the project decides on its own.
    pub keep: Vec<String>,
}

#[derive(Serialize)]
pub struct Report {
    pub source: String,
    pub pin: String,
    pub target: String,
    pub newest: String,
    pub files: Vec<File>,
    pub project_only: Vec<String>,
}

#[derive(Serialize)]
pub struct File {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_path: Option<String>,
    pub kept: bool,
    #[serde(flatten)]
    pub state: State,
}

/// The state of one template path in the project. A commit is a short hash, and `newer` counts the later versions
/// up to the target.
#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum State {
    /// The file equals the target.
    Current,
    /// The file equals the pinned version, and the template changed it before the target.
    AtPin { newer: usize },
    /// The file equals a version older than the pin, so an earlier update missed it.
    BehindPin {
        equals: String,
        date: String,
        newer: usize,
    },
    /// The file equals a version newer than the pin, so a change came in without a pin move.
    AheadOfPin {
        equals: String,
        date: String,
        newer: usize,
    },
    /// The file equals no version. `removed_lines` holds its lines that an older version had and the target dropped.
    Changed {
        closest: String,
        date: String,
        closest_before_pin: bool,
        removed_lines: Vec<String>,
        missing_lines: usize,
    },
    /// The target has the file, and the project does not.
    Missing {
        added: String,
        date: String,
        added_before_pin: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        deleted_by_project: Option<String>,
    },
    /// The template deleted the file before the target, and the project still has it.
    Deleted {
        deleted: String,
        date: String,
        equals_last: bool,
    },
    /// The template moved the file before the target, and the project still has the old path.
    Renamed { to: String },
}

impl File {
    /// Whether the file needs work to match the target. A changed file needs work only when it holds removed lines.
    pub fn is_finding(&self) -> bool {
        if self.kept {
            return false;
        }
        match &self.state {
            State::Current => false,
            State::Changed { removed_lines, .. } => !removed_lines.is_empty(),
            _ => true,
        }
    }
}

impl Report {
    pub fn findings(&self) -> usize {
        self.files.iter().filter(|f| f.is_finding()).count()
    }
}

/// Runs the check and returns its report.
pub fn run(opts: &Options) -> Result<Report> {
    let lock = Lock::read(&opts.root)?;
    let (src, source) = match &opts.source {
        Some(path) => (path.clone(), path.display().to_string()),
        None => (fetch(&lock)?, lock.url()),
    };
    let pin = resolve(&src, &lock.rev).with_context(|| {
        format!(
            "the pin {} of flake.lock is not a commit of the template",
            lock.rev
        )
    })?;
    let target = match &opts.to {
        Some(rev) => resolve(&src, rev)?,
        None => pin.clone(),
    };
    let newest = resolve(&src, "HEAD")?;
    let history = History::read(&src, &newest)?;
    let at = |rev: &str, what: &str| {
        history.index(rev).with_context(|| {
            format!("the {what} {rev} is not on the first-parent history of the template")
        })
    };
    let ctx = Run {
        pin: at(&pin, "pin")?,
        target: at(&target, "target")?,
        pin_tree: tree(&src, &pin)?,
        target_tree: tree(&src, &target)?,
        project: project_files(&opts.root)?,
        keep: keep_list(&opts.root, &opts.keep)?,
        names: names(&opts.names)?,
        blobs: Blobs::open(&src)?,
        history,
    };
    let (files, project_only) = classify(opts, ctx)?;
    Ok(Report {
        source,
        pin: short(&pin),
        target: short(&target),
        newest: short(&newest),
        files,
        project_only,
    })
}

/// The input `template` of `flake.lock`.
struct Lock {
    rev: String,
    owner: String,
    repo: String,
}

impl Lock {
    fn read(root: &Path) -> Result<Self> {
        let text =
            std::fs::read_to_string(root.join("flake.lock")).context("reading flake.lock")?;
        let lock: serde_json::Value = serde_json::from_str(&text).context("parsing flake.lock")?;
        let node = &lock["nodes"]["template"];
        let field = |path: &[&str]| {
            let mut v = node;
            for key in path {
                v = &v[*key];
            }
            v.as_str().map(str::to_owned)
        };
        let Some(rev) = field(&["locked", "rev"]) else {
            bail!("flake.lock has no input named template with a locked commit");
        };
        Ok(Self {
            rev,
            owner: field(&["original", "owner"]).unwrap_or_default(),
            repo: field(&["original", "repo"]).unwrap_or_default(),
        })
    }

    fn url(&self) -> String {
        format!("https://github.com/{}/{}.git", self.owner, self.repo)
    }
}

/// Clones the template with its full history into the cache, or fetches it again, and returns the clone.
fn fetch(lock: &Lock) -> Result<PathBuf> {
    if lock.owner.is_empty() || lock.repo.is_empty() {
        bail!(
            "the input template of flake.lock is not on GitHub, so pass --source with a clone of it"
        );
    }
    let cache = match std::env::var_os("XDG_CACHE_HOME") {
        Some(dir) => PathBuf::from(dir),
        None => PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?).join(".cache"),
    };
    let dir = cache
        .join("tabkit/template")
        .join(format!("{}-{}.git", lock.owner, lock.repo));
    let url = lock.url();
    if dir.exists() {
        git(
            &dir,
            &[
                "fetch",
                "--quiet",
                "--prune",
                "--force",
                &url,
                "+refs/heads/*:refs/heads/*",
            ],
        )?;
    } else {
        std::fs::create_dir_all(dir.parent().unwrap_or(&dir))?;
        let status = Command::new("git")
            .args(["clone", "--quiet", "--bare", &url])
            .arg(&dir)
            .status()
            .context("running git clone")?;
        if !status.success() {
            bail!("git clone {url} failed");
        }
    }
    Ok(dir)
}

fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "core.quotepath=off"])
        .args(args)
        .output()
        .context("running git")?;
    if !out.status.success() {
        bail!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn resolve(src: &Path, rev: &str) -> Result<String> {
    Ok(git(
        src,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{rev}^{{commit}}"),
        ],
    )?
    .trim()
    .to_owned())
}

fn short(rev: &str) -> String {
    rev.chars().take(8).collect()
}

/// One change of a path in one commit: a new blob, or `None` when the path went away.
struct Change {
    commit: usize,
    blob: Option<String>,
}

/// The first-parent history of the template, oldest first.
struct History {
    commits: Vec<(String, String)>,
    paths: BTreeMap<String, Vec<Change>>,
    renames: Vec<(usize, String, String)>,
}

impl History {
    fn read(src: &Path, newest: &str) -> Result<Self> {
        let log = git(
            src,
            &[
                "log",
                "--reverse",
                "--first-parent",
                "-m",
                "--root",
                "--raw",
                "--no-abbrev",
                "-M",
                "--format=C %H %ad",
                "--date=short",
                newest,
            ],
        )?;
        let mut h = Self {
            commits: Vec::new(),
            paths: BTreeMap::new(),
            renames: Vec::new(),
        };
        for line in log.lines() {
            if let Some(rest) = line.strip_prefix("C ") {
                let (sha, date) = rest.split_once(' ').unwrap_or((rest, ""));
                h.commits.push((sha.to_owned(), date.to_owned()));
                continue;
            }
            let Some(raw) = line.strip_prefix(':') else {
                continue;
            };
            let commit = h.commits.len().saturating_sub(1);
            let mut parts = raw.split('\t');
            let meta: Vec<&str> = parts
                .next()
                .unwrap_or_default()
                .split_whitespace()
                .collect();
            let paths: Vec<&str> = parts.collect();
            let (Some(blob), Some(status), Some(first)) = (meta.get(3), meta.get(4), paths.first())
            else {
                continue;
            };
            let mut push = |path: &str, blob: Option<&str>| {
                h.paths.entry(path.to_owned()).or_default().push(Change {
                    commit,
                    blob: blob.map(str::to_owned),
                });
            };
            if status.starts_with('R') {
                let to = paths.get(1).copied().unwrap_or(first);
                push(first, None);
                push(to, Some(blob));
                h.renames.push((commit, (*first).to_owned(), to.to_owned()));
            } else if *status == "D" {
                push(first, None);
            } else {
                push(first, Some(blob));
            }
        }
        Ok(h)
    }

    fn index(&self, rev: &str) -> Option<usize> {
        self.commits.iter().position(|(sha, _)| sha == rev)
    }

    fn commit(&self, i: usize) -> (String, String) {
        let (sha, date) = &self.commits[i];
        (short(sha), date.clone())
    }

    /// The versions of a path, oldest first.
    fn versions(&self, path: &str) -> Vec<(usize, &str)> {
        self.paths
            .get(path)
            .into_iter()
            .flatten()
            .filter_map(|c| c.blob.as_deref().map(|b| (c.commit, b)))
            .collect()
    }

    /// The name that a path has at commit `upto`, after each rename up to it.
    fn final_name(&self, path: &str, upto: usize) -> String {
        let mut name = path.to_owned();
        let mut seen = BTreeSet::new();
        loop {
            let next = self
                .renames
                .iter()
                .rev()
                .find(|(c, from, _)| *c <= upto && *from == name)
                .map(|(_, _, to)| to.clone());
            match next {
                Some(to) if seen.insert(name.clone()) => name = to,
                _ => return name,
            }
        }
    }
}

fn tree(src: &Path, rev: &str) -> Result<HashMap<String, String>> {
    Ok(git(src, &["ls-tree", "-r", rev])?
        .lines()
        .filter_map(|line| {
            let (meta, path) = line.split_once('\t')?;
            let mut f = meta.split_whitespace();
            (f.nth(1)? == "blob")
                .then(|| (path.to_owned(), f.next().unwrap_or_default().to_owned()))
        })
        .collect())
}

fn project_files(root: &Path) -> Result<BTreeSet<String>> {
    Ok(git(root, &["ls-files"])?
        .lines()
        .filter(|p| root.join(p).is_file())
        .map(str::to_owned)
        .collect())
}

/// The `--keep` values, and the paths of the existing `.config/template-keep.txt` of the project.
fn keep_list(root: &Path, args: &[String]) -> Result<Vec<String>> {
    let mut keep = args.to_vec();
    let file = root.join(".config/template-keep.txt");
    if file.is_file() {
        let text = std::fs::read_to_string(file)?;
        keep.extend(
            text.lines()
                .map(str::trim)
                .filter(|l| !l.is_empty() && !l.starts_with('#'))
                .map(str::to_owned),
        );
    }
    Ok(keep)
}

fn kept(keep: &[String], path: &str) -> bool {
    keep.iter().any(|k| {
        let dir = k.trim_end_matches('/');
        path == dir
            || path
                .strip_prefix(dir)
                .is_some_and(|rest| rest.starts_with('/'))
    })
}

/// Turns each project value back into the template value. The longest project value wins where two overlap.
struct Names {
    pattern: Option<Regex>,
    to: HashMap<Vec<u8>, Vec<u8>>,
}

fn names(pairs: &[(String, String)]) -> Result<Names> {
    let mut sorted: Vec<&(String, String)> = pairs.iter().filter(|(_, p)| !p.is_empty()).collect();
    sorted.sort_by_key(|(_, p)| std::cmp::Reverse(p.len()));
    let pattern = if sorted.is_empty() {
        None
    } else {
        let alt: Vec<String> = sorted.iter().map(|(_, p)| regex::escape(p)).collect();
        Some(Regex::new(&alt.join("|"))?)
    };
    let to = sorted
        .iter()
        .map(|(t, p)| (p.as_bytes().to_vec(), t.as_bytes().to_vec()))
        .collect();
    Ok(Names { pattern, to })
}

impl Names {
    fn apply(&self, text: Vec<u8>) -> Vec<u8> {
        match &self.pattern {
            None => text,
            Some(re) => re
                .replace_all(&text, |c: &regex::bytes::Captures| self.to[&c[0]].clone())
                .into_owned(),
        }
    }
}

/// Reads blobs through one `git cat-file --batch` process, and keeps each blob that it read.
struct Blobs {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    cache: HashMap<String, Rc<[u8]>>,
}

impl Blobs {
    fn open(src: &Path) -> Result<Self> {
        let mut child = Command::new("git")
            .arg("-C")
            .arg(src)
            .args(["cat-file", "--batch"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .context("running git cat-file")?;
        let stdin = child.stdin.take().context("no stdin")?;
        let stdout = BufReader::new(child.stdout.take().context("no stdout")?);
        Ok(Self {
            child,
            stdin,
            stdout,
            cache: HashMap::new(),
        })
    }

    fn get(&mut self, sha: &str) -> Result<Rc<[u8]>> {
        if let Some(b) = self.cache.get(sha) {
            return Ok(b.clone());
        }
        writeln!(self.stdin, "{sha}")?;
        self.stdin.flush()?;
        let mut header = String::new();
        self.stdout.read_line(&mut header)?;
        let size: usize = header
            .split_whitespace()
            .nth(2)
            .and_then(|s| s.parse().ok())
            .with_context(|| format!("git cat-file cannot read {sha}: {}", header.trim()))?;
        let mut buf = vec![0; size + 1];
        self.stdout.read_exact(&mut buf)?;
        buf.pop();
        let blob: Rc<[u8]> = buf.into();
        self.cache.insert(sha.to_owned(), blob.clone());
        Ok(blob)
    }
}

impl Drop for Blobs {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct Run {
    pin: usize,
    target: usize,
    pin_tree: HashMap<String, String>,
    target_tree: HashMap<String, String>,
    project: BTreeSet<String>,
    keep: Vec<String>,
    names: Names,
    blobs: Blobs,
    history: History,
}

/// A project file as it is, and with each project value turned back into the template value.
struct Content {
    raw: Vec<u8>,
    renamed: Vec<u8>,
}

impl Content {
    /// Whether the file equals a template blob. The raw text counts too, as a template can hold a project value.
    fn is(&self, blob: &[u8]) -> bool {
        self.renamed == blob || self.raw == blob
    }
}

/// The trimmed lines of a text that are not empty.
fn lines(text: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(text)
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The count of lines that one text has and the other lacks, in both directions.
fn distance(a: &[String], b: &[String]) -> usize {
    let mut count: HashMap<&str, isize> = HashMap::new();
    for l in a {
        *count.entry(l).or_default() += 1;
    }
    for l in b {
        *count.entry(l).or_default() -= 1;
    }
    count.values().map(|n| n.unsigned_abs()).sum()
}

impl Run {
    /// The project path of a template path: the same path, or the first `--path` prefix that the project has.
    fn project_path(&self, opts: &Options, path: &str) -> Option<String> {
        if self.project.contains(path) {
            return Some(path.to_owned());
        }
        opts.paths.iter().find_map(|(t, p)| {
            let q = format!("{p}{}", path.strip_prefix(t.as_str())?);
            self.project.contains(&q).then_some(q)
        })
    }

    fn read_project(&self, opts: &Options, path: &str) -> Result<Content> {
        let raw = std::fs::read(opts.root.join(path)).with_context(|| format!("reading {path}"))?;
        Ok(Content {
            renamed: self.names.apply(raw.clone()),
            raw,
        })
    }

    /// The distinct versions of a path after commit `after`, up to the target, that differ from `content`.
    fn newer(
        &mut self,
        versions: &[(usize, &str)],
        after: usize,
        content: &Content,
    ) -> Result<usize> {
        let mut seen = BTreeSet::new();
        for (c, b) in versions {
            if *c > after && *c <= self.target && !content.is(&self.blobs.get(b)?) {
                seen.insert(*b);
            }
        }
        Ok(seen.len())
    }

    fn missing(&self, opts: &Options, path: &str, first: usize) -> Result<State> {
        let deleted = git(
            &opts.root,
            &[
                "log",
                "-1",
                "--diff-filter=D",
                "--format=%h %ad %s",
                "--date=short",
                "--",
                path,
            ],
        )?;
        let (added, date) = self.history.commit(first);
        Ok(State::Missing {
            added,
            date,
            added_before_pin: first <= self.pin,
            deleted_by_project: Some(deleted.trim().to_owned()).filter(|d| !d.is_empty()),
        })
    }

    fn present(&mut self, path: &str, content: &Content) -> Result<State> {
        let target_blob = self.target_tree[path].clone();
        if content.is(&self.blobs.get(&target_blob)?) {
            return Ok(State::Current);
        }
        let versions: Vec<(usize, String)> = self
            .history
            .versions(path)
            .into_iter()
            .map(|(c, b)| (c, b.to_owned()))
            .collect();
        let refs: Vec<(usize, &str)> = versions.iter().map(|(c, b)| (*c, b.as_str())).collect();
        let mut matched = None;
        for (c, b) in &refs {
            if content.is(&self.blobs.get(b)?) {
                matched = Some(*c);
            }
        }
        if let Some(m) = matched {
            let at_pin = match self.pin_tree.get(path).cloned() {
                Some(b) => content.is(&self.blobs.get(&b)?),
                None => false,
            };
            let newer = self.newer(&refs, m, content)?;
            let (equals, date) = self.history.commit(m);
            return Ok(if at_pin {
                State::AtPin { newer }
            } else if m > self.pin {
                State::AheadOfPin {
                    equals,
                    date,
                    newer,
                }
            } else {
                State::BehindPin {
                    equals,
                    date,
                    newer,
                }
            });
        }
        self.changed(&refs, &target_blob, content)
    }

    fn changed(
        &mut self,
        refs: &[(usize, &str)],
        target_blob: &str,
        content: &Content,
    ) -> Result<State> {
        let mine = lines(&content.renamed);
        let target = lines(&self.blobs.get(target_blob)?);
        let mut ever = BTreeSet::new();
        let mut best: Option<(usize, usize)> = None;
        for (c, b) in refs {
            let theirs = lines(&self.blobs.get(b)?);
            let d = distance(&theirs, &mine);
            if best.is_none_or(|(bd, _)| d < bd) {
                best = Some((d, *c));
            }
            if *c <= self.target {
                ever.extend(theirs);
            }
        }
        let target_set: BTreeSet<&String> = target.iter().collect();
        let mine_set: BTreeSet<&String> = mine.iter().collect();
        let removed_lines = mine_set
            .iter()
            .filter(|l| !target_set.contains(*l) && ever.contains(**l))
            .map(|l| (*l).clone())
            .collect();
        let missing_lines = target_set.iter().filter(|l| !mine_set.contains(*l)).count();
        let closest = best.map_or(self.target, |(_, c)| c);
        let (sha, date) = self.history.commit(closest);
        Ok(State::Changed {
            closest: sha,
            date,
            closest_before_pin: closest < self.pin,
            removed_lines,
            missing_lines,
        })
    }
}

/// Gives each template path up to the target its state, and returns them with the paths of the project alone.
fn classify(opts: &Options, mut ctx: Run) -> Result<(Vec<File>, Vec<String>)> {
    let all: Vec<String> = ctx
        .history
        .paths
        .iter()
        .filter(|(p, changes)| {
            !p.starts_with("template/") && changes.iter().any(|c| c.commit <= ctx.target)
        })
        .map(|(p, _)| p.clone())
        .collect();
    // The new path of a file that the project still has at its old path. Its rename reports it, not a missing file.
    let moved: BTreeSet<String> = all
        .iter()
        .filter(|p| !ctx.target_tree.contains_key(*p) && ctx.project_path(opts, p).is_some())
        .map(|p| ctx.history.final_name(p, ctx.target))
        .filter(|to| ctx.target_tree.contains_key(to))
        .collect();
    let mut files = Vec::new();
    let mut used = BTreeSet::new();
    for path in all {
        let project_path = ctx.project_path(opts, &path);
        if let Some(p) = &project_path {
            used.insert(p.clone());
        }
        let state = if ctx.target_tree.contains_key(&path) {
            match &project_path {
                None if moved.contains(&path) => continue,
                None => {
                    let first = ctx
                        .history
                        .versions(&path)
                        .first()
                        .map_or(ctx.target, |v| v.0);
                    ctx.missing(opts, &path, first)?
                }
                Some(p) => {
                    let content = ctx.read_project(opts, p)?;
                    ctx.present(&path, &content)?
                }
            }
        } else {
            let Some(p) = &project_path else {
                continue;
            };
            let to = ctx.history.final_name(&path, ctx.target);
            if to != path && ctx.target_tree.contains_key(&to) {
                State::Renamed { to }
            } else {
                deleted(&mut ctx, opts, &path, p)?
            }
        };
        let is_kept =
            kept(&ctx.keep, &path) || project_path.as_deref().is_some_and(|p| kept(&ctx.keep, p));
        files.push(File {
            project_path: project_path.filter(|p| *p != path),
            path,
            kept: is_kept,
            state,
        });
    }
    let project_only = ctx
        .project
        .iter()
        .filter(|p| !used.contains(*p))
        .cloned()
        .collect();
    Ok((files, project_only))
}

fn deleted(ctx: &mut Run, opts: &Options, path: &str, project_path: &str) -> Result<State> {
    let changes: Vec<(usize, Option<String>)> = ctx.history.paths[path]
        .iter()
        .filter(|c| c.commit <= ctx.target)
        .map(|c| (c.commit, c.blob.clone()))
        .collect();
    let gone = changes
        .iter()
        .rev()
        .find(|c| c.1.is_none())
        .map_or(ctx.target, |c| c.0);
    let content = ctx.read_project(opts, project_path)?;
    let equals_last = match changes.iter().rev().find_map(|c| c.1.clone()) {
        Some(b) => content.is(&ctx.blobs.get(&b)?),
        None => false,
    };
    let (deleted, date) = ctx.history.commit(gone);
    Ok(State::Deleted {
        deleted,
        date,
        equals_last,
    })
}

/// The report as text: one section for each state that needs a look, then the counts.
pub fn render(report: &Report) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "Template {}: pin {}, target {}, newest {}.",
        report.source, report.pin, report.target, report.newest
    );
    let sections: [(&str, &str); 8] = [
        (
            "behind_pin",
            "Equal a template version older than the pin. An earlier update missed them",
        ),
        (
            "ahead_of_pin",
            "Equal a template version newer than the pin. They came in without a pin move",
        ),
        ("missing", "In the target, not in the project"),
        ("deleted", "Deleted by the template, still in the project"),
        (
            "renamed",
            "Moved by the template, still at the old path in the project",
        ),
        (
            "at_pin",
            "Equal the pinned version. The target changed them",
        ),
        (
            "removed",
            "Changed by the project, with lines that the template removed",
        ),
        (
            "changed",
            "Changed by the project, with no line that the template removed",
        ),
    ];
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for (key, title) in sections {
        let rows: Vec<String> = report
            .files
            .iter()
            .filter(|f| section(f) == key)
            .map(row)
            .collect();
        counts.insert(key, rows.len());
        if rows.is_empty() || key == "changed" {
            continue;
        }
        let _ = writeln!(out, "\n{title}: {}", rows.len());
        for r in rows {
            let _ = writeln!(out, "  {r}");
        }
    }
    let current = report
        .files
        .iter()
        .filter(|f| section(f) == "current")
        .count();
    let _ = writeln!(
        out,
        "\nCurrent {current}, changed with no removed line {}, project only {}.",
        counts["changed"],
        report.project_only.len()
    );
    let findings = report.findings();
    if findings == 0 {
        let _ = writeln!(
            out,
            "✓ The project matches the target in every template file it keeps."
        );
    } else {
        let _ = writeln!(
            out,
            "✗ {findings} template files need a look. Kept files are not counted."
        );
    }
    out
}

fn section(f: &File) -> &'static str {
    match &f.state {
        State::Current => "current",
        State::AtPin { .. } => "at_pin",
        State::BehindPin { .. } => "behind_pin",
        State::AheadOfPin { .. } => "ahead_of_pin",
        State::Changed { removed_lines, .. } if removed_lines.is_empty() => "changed",
        State::Changed { .. } => "removed",
        State::Missing { .. } => "missing",
        State::Deleted { .. } => "deleted",
        State::Renamed { .. } => "renamed",
    }
}

fn row(f: &File) -> String {
    let mut s = f.path.clone();
    if let Some(p) = &f.project_path {
        let _ = write!(s, " at {p}");
    }
    let detail = match &f.state {
        State::Current => String::new(),
        State::AtPin { newer } => format!("{newer} newer versions"),
        State::BehindPin {
            equals,
            date,
            newer,
        }
        | State::AheadOfPin {
            equals,
            date,
            newer,
        } => {
            format!("equals {equals} of {date}, {newer} newer versions")
        }
        State::Changed {
            closest,
            date,
            removed_lines,
            missing_lines,
            ..
        } => {
            let mut d = format!(
                "closest to {closest} of {date}, {missing_lines} lines of the target missing"
            );
            for l in removed_lines {
                let _ = write!(d, "\n      removed: {l}");
            }
            d
        }
        State::Missing {
            added,
            date,
            added_before_pin,
            deleted_by_project,
        } => {
            let when = if *added_before_pin { "before" } else { "after" };
            let mut d = format!("added in {added} of {date}, {when} the pin");
            if let Some(del) = deleted_by_project {
                let _ = write!(d, ", deleted by the project in {del}");
            }
            d
        }
        State::Deleted {
            deleted,
            date,
            equals_last,
        } => {
            let same = if *equals_last {
                ", equal to its last version"
            } else {
                ""
            };
            format!("deleted in {deleted} of {date}{same}")
        }
        State::Renamed { to } => format!("now {to}"),
    };
    let kept = if f.kept { ", kept by the project" } else { "" };
    format!("{s}: {detail}{kept}")
}
