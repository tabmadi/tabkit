//! `commit-links`: a report of the commits that no issue covers. It only prints, and it always succeeds.

use std::collections::{HashMap, HashSet};
use std::fs;

use anyhow::{Context, Result, bail};
use regex::Regex;
use serde_json::Value;

use super::{exec, ok, step, warn};

const USAGE: &str = "usage: tabkit-ops commit-links [--since <N>d]";

/// Titles that need no issue: releases, pin updates, submodule pointers, and the promotions that CI commits.
const EXEMPT: [&str; 5] = [
    "chore: release",
    "chore: update",
    "chore: point to",
    "chore(deps)",
    "chore(deploy): promote",
];

/// The forge that holds the issues, from the `origin` remote.
#[derive(Debug, PartialEq, Eq)]
struct Remote {
    host: String,
    repo: String,
}

fn parse_remote(url: &str) -> Option<Remote> {
    let url = url.trim().trim_end_matches('/').trim_end_matches(".git");
    let (host, path) = if let Some((_, rest)) = url.split_once("://") {
        let (authority, path) = rest.split_once('/')?;
        let host = authority.rsplit('@').next().unwrap_or(authority);
        (host.split(':').next().unwrap_or(host), path)
    } else {
        // The scp form, `git@host:owner/repo`.
        let (authority, path) = url.split_once(':')?;
        (authority.rsplit('@').next().unwrap_or(authority), path)
    };
    let mut parts = path.split('/').filter(|p| !p.is_empty());
    let (owner, name) = (parts.next()?, parts.next()?);
    Some(Remote {
        host: host.to_string(),
        repo: format!("{owner}/{name}"),
    })
}

struct Commit {
    sha: String,
    date: String,
    title: String,
}

/// What the forge says about links: the text of every issue, and the merged pull requests.
#[derive(Default)]
struct Forge {
    issue_texts: Vec<String>,
    /// The pull request of each commit, by full SHA.
    pull_of: HashMap<String, u64>,
    /// The description of each pull request.
    pull_bodies: HashMap<u64, String>,
}

fn has_issue_ref(text: &str) -> bool {
    Regex::new(r"#\d+").expect("a valid pattern").is_match(text)
}

/// The hex words of 7 or more digits in the issue texts. A commit is mentioned when one of them starts its SHA.
fn hex_words(texts: &[String]) -> HashSet<String> {
    let hex = Regex::new(r"\b[0-9a-f]{7,40}\b").expect("a valid pattern");
    texts
        .iter()
        .flat_map(|t| hex.find_iter(t).map(|m| m.as_str().to_string()))
        .collect()
}

fn mentioned(sha: &str, words: &HashSet<String>) -> bool {
    words.iter().any(|w| sha.starts_with(w.as_str()))
}

fn exempt(title: &str) -> bool {
    EXEMPT.iter().any(|p| title.starts_with(p))
}

/// An issue names a pull request by `#N`, or by its URL.
fn names_pull(texts: &[String], number: u64) -> bool {
    let pattern = Regex::new(&format!(r"(#|/pulls?/){number}\b")).expect("a valid pattern");
    texts.iter().any(|t| pattern.is_match(t))
}

fn linked(commit: &Commit, forge: &Forge, words: &HashSet<String>) -> bool {
    if has_issue_ref(&commit.title) || mentioned(&commit.sha, words) {
        return true;
    }
    forge.pull_of.get(&commit.sha).is_some_and(|number| {
        forge
            .pull_bodies
            .get(number)
            .is_some_and(|body| has_issue_ref(body))
            || names_pull(&forge.issue_texts, *number)
    })
}

fn since_days(args: &[String]) -> Result<u32> {
    match args.iter().position(|a| a == "--since") {
        None => Ok(30),
        Some(index) => args
            .get(index + 1)
            .and_then(|v| v.strip_suffix('d'))
            .and_then(|v| v.parse().ok())
            .context(USAGE),
    }
}

fn commits(since: &str) -> Result<Vec<Commit>> {
    let log = exec::output(
        "git",
        &[
            "log",
            "--no-merges",
            &format!("--since={since}"),
            "--format=%H%x09%cs%x09%s",
        ],
    )?;
    Ok(log
        .lines()
        .filter_map(|line| {
            let mut fields = line.splitn(3, '\t');
            Some(Commit {
                sha: fields.next()?.to_string(),
                date: fields.next()?.to_string(),
                title: fields.next()?.to_string(),
            })
        })
        .collect())
}

fn text(value: &Value, key: &str) -> String {
    value[key].as_str().unwrap_or_default().to_string()
}

/// FORGE_TOKEN from the environment, or from the `.env` file of the repository.
fn forge_token() -> Option<String> {
    if let Ok(token) = std::env::var("FORGE_TOKEN")
        && !token.is_empty()
    {
        return Some(token);
    }
    fs::read_to_string(".env").ok()?.lines().find_map(|line| {
        let line = line.trim().trim_start_matches("export ");
        let value = line.strip_prefix("FORGE_TOKEN=")?;
        Some(value.trim_matches(['"', '\'']).to_string()).filter(|v| !v.is_empty())
    })
}

/// Every item of a paged Forgejo list.
fn forgejo_pages(config: &str, url: &str) -> Result<Vec<Value>> {
    let mut items = Vec::new();
    for page in 1.. {
        let separator = if url.contains('?') { '&' } else { '?' };
        let paged = format!("{url}{separator}limit=50&page={page}");
        let (success, out) = exec::curl(config, &["-fsS", &paged])?;
        if !success {
            bail!("the forge refused {url}");
        }
        let batch: Vec<Value> =
            serde_json::from_str(&out).context("a bad answer from the forge")?;
        if batch.is_empty() {
            break;
        }
        items.extend(batch);
    }
    Ok(items)
}

fn forgejo(remote: &Remote, since: &str) -> Result<Forge> {
    let token = forge_token().context("FORGE_TOKEN is unset, and .env does not hold it")?;
    let config = format!(
        "header = {}\n",
        exec::curl_quote(&format!("Authorization: token {token}"))
    );
    let base = format!("https://{}/api/v1/repos/{}", remote.host, remote.repo);
    let mut forge = Forge::default();
    for issue in forgejo_pages(&config, &format!("{base}/issues?state=all&type=issues"))? {
        forge.issue_texts.push(text(&issue, "body"));
    }
    for comment in forgejo_pages(&config, &format!("{base}/issues/comments"))? {
        if text(&comment, "pull_request_url").is_empty() {
            forge.issue_texts.push(text(&comment, "body"));
        }
    }
    for pull in forgejo_pages(&config, &format!("{base}/pulls?state=closed"))? {
        if pull["merged_at"]
            .as_str()
            .is_none_or(|merged| merged < since)
        {
            continue;
        }
        let Some(number) = pull["number"].as_u64() else {
            continue;
        };
        forge.pull_bodies.insert(number, text(&pull, "body"));
        let merge = text(&pull, "merge_commit_sha");
        if !merge.is_empty() {
            forge.pull_of.insert(merge, number);
        }
        let url =
            format!("{base}/pulls/{number}/commits?stat=false&verification=false&files=false");
        for commit in forgejo_pages(&config, &url)? {
            forge.pull_of.insert(text(&commit, "sha"), number);
        }
    }
    Ok(forge)
}

/// Every item of a paged GitHub list, through `gh`, one JSON value per line.
fn gh_items(path: &str) -> Result<Vec<Value>> {
    let out = exec::output("gh", &["api", "--paginate", path, "--jq", ".[]"])
        .with_context(|| format!("gh cannot read {path}. Run `gh auth login`"))?;
    out.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).context("a bad answer from gh"))
        .collect()
}

fn github(remote: &Remote, commits: &[Commit]) -> Result<Forge> {
    let base = format!("repos/{}", remote.repo);
    let mut forge = Forge::default();
    let mut pulls = HashSet::new();
    for issue in gh_items(&format!("{base}/issues?state=all&per_page=100"))? {
        if issue.get("pull_request").is_some() {
            if let Some(number) = issue["number"].as_u64() {
                pulls.insert(number);
            }
            continue;
        }
        forge.issue_texts.push(text(&issue, "body"));
    }
    for comment in gh_items(&format!("{base}/issues/comments?per_page=100"))? {
        let on_pull = text(&comment, "issue_url")
            .rsplit('/')
            .next()
            .and_then(|n| n.parse::<u64>().ok())
            .is_some_and(|n| pulls.contains(&n));
        if !on_pull {
            forge.issue_texts.push(text(&comment, "body"));
        }
    }
    for commit in commits {
        // A commit that is not pushed yet has no pull request, and GitHub answers 422 for it.
        let Ok(pulls) = gh_items(&format!("{base}/commits/{}/pulls", commit.sha)) else {
            continue;
        };
        for pull in pulls {
            if let Some(number) = pull["number"].as_u64() {
                forge.pull_of.insert(commit.sha.clone(), number);
                forge.pull_bodies.insert(number, text(&pull, "body"));
            }
        }
    }
    Ok(forge)
}

fn report(args: &[String]) -> Result<()> {
    let days = since_days(args)?;
    let since = exec::output("date", &["-u", "-d", &format!("-{days} days"), "+%F"])?
        .trim()
        .to_string();
    let url = exec::output("git", &["remote", "get-url", "origin"])
        .context("this repository has no origin remote")?;
    let remote =
        parse_remote(&url).with_context(|| format!("cannot read the remote {}", url.trim()))?;
    let commits = commits(&since)?;
    step(&format!(
        "reading the issues and pull requests of {} on {}",
        remote.repo, remote.host
    ));
    let forge = if remote.host == "github.com" {
        github(&remote, &commits)?
    } else {
        forgejo(&remote, &since)?
    };
    let words = hex_words(&forge.issue_texts);
    let loose: Vec<&Commit> = commits
        .iter()
        .filter(|c| !linked(c, &forge, &words))
        .collect();
    let counted = loose.iter().filter(|c| !exempt(&c.title)).count();
    if counted == 0 {
        ok(&format!(
            "every one of {} commits since {since} is linked to an issue, or exempt",
            commits.len()
        ));
        return Ok(());
    }
    println!(
        "✗ {counted} of {} commits since {since} are not linked to an issue",
        commits.len()
    );
    for c in loose {
        let mark = if exempt(&c.title) { " (exempt)" } else { "" };
        println!(
            "  {} {} {}{mark}",
            &c.sha[..c.sha.len().min(8)],
            c.date,
            c.title
        );
    }
    Ok(())
}

/// A report for a person to act on. A failure to read the forge is a warning, and never fails the caller.
pub fn run(args: &[String]) -> Result<()> {
    if let Err(error) = report(args) {
        warn(&format!("no report: {error:#}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn commit(sha: &str, title: &str) -> Commit {
        Commit {
            sha: sha.to_string(),
            date: "2026-12-12".to_string(),
            title: title.to_string(),
        }
    }

    #[test]
    fn reads_each_remote_form() {
        let forgejo = Remote {
            host: "forge.example.com".to_string(),
            repo: "platform/example".to_string(),
        };
        assert_eq!(
            parse_remote("ssh://git@forge.example.com:2222/platform/example.git"),
            Some(forgejo)
        );
        let github = Some(Remote {
            host: "github.com".to_string(),
            repo: "tabmadi/tabkit".to_string(),
        });
        assert_eq!(parse_remote("git@github.com:tabmadi/tabkit.git\n"), github);
        assert_eq!(parse_remote("https://github.com/tabmadi/tabkit"), github);
    }

    #[test]
    fn a_short_sha_in_an_issue_links_the_commit() {
        let words = hex_words(&["Fixed in 7c77dd2, see the log".to_string()]);
        let forge = Forge::default();
        assert!(linked(&commit("7c77dd21aa00", "fix: a"), &forge, &words));
        assert!(!linked(&commit("8c77dd21aa00", "fix: b"), &forge, &words));
    }

    #[test]
    fn a_title_with_an_issue_number_is_linked() {
        let forge = Forge::default();
        assert!(linked(
            &commit("abc", "fix: the bundle list, closes #145"),
            &forge,
            &HashSet::new()
        ));
    }

    #[test]
    fn a_pull_request_links_its_commits() {
        let mut forge = Forge::default();
        forge.pull_of.insert("aaa".to_string(), 7);
        forge.pull_of.insert("bbb".to_string(), 8);
        forge.pull_bodies.insert(7, "Closes #12".to_string());
        forge.pull_bodies.insert(8, "No issue".to_string());
        let words = HashSet::new();
        assert!(linked(&commit("aaa", "fix: a"), &forge, &words));
        assert!(!linked(&commit("bbb", "fix: b"), &forge, &words));
        forge
            .issue_texts
            .push("Done in https://forge.example.com/platform/example/pulls/8".to_string());
        assert!(linked(&commit("bbb", "fix: b"), &forge, &words));
    }

    #[test]
    fn releases_and_pointers_are_exempt() {
        assert!(exempt("chore: release v0.38.2"));
        assert!(exempt("chore(deps): update rust"));
        assert!(exempt("chore(deploy): promote 00f87be8be66 [skip ci]"));
        assert!(!exempt("fix(runner): free nix store space"));
    }
}
