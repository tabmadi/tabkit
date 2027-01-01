//! The health of the pipeline, per the testing ADR of a platform: master must be green before more work merges, each
//! stage stays inside its time budget, and a test that passed only on retry is reported.

use std::fmt::Write as _;
use std::fs;
use std::io::Write as _;

use anyhow::{Context, Result, bail};
use serde_json::Value;

use super::{exec, ok, warn};

/// Appends a line to the job summary, when the forge gives one.
fn summary(line: &str) -> Result<()> {
    if let Some(path) = std::env::var_os("GITHUB_STEP_SUMMARY").filter(|v| !v.is_empty()) {
        writeln!(
            fs::OpenOptions::new()
                .append(true)
                .create(true)
                .open(path)?,
            "{line}"
        )?;
    }
    Ok(())
}

fn variable(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

/// The API of the forge: GitHub, or Forgejo, whose API URL ends in `/api/v1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Forge {
    GitHub,
    Forgejo,
}

impl Forge {
    pub fn of(api: &str) -> Self {
        if api.trim_end_matches('/').ends_with("/api/v1") {
            Self::Forgejo
        } else {
            Self::GitHub
        }
    }
}

/// The conclusion of the last finished run of a workflow, or an empty string when none can be read. A skipped or
/// cancelled run decides nothing, so it is passed over. On GitHub `body` is the runs list of the workflow. On Forgejo it
/// is the task list of the repository, with one task for each job: a run fails when one of its jobs fails.
pub fn last_conclusion(forge: Forge, body: &str, workflow: &str, branch: Option<&str>) -> String {
    let Ok(value) = serde_json::from_str::<Value>(body) else {
        return String::new();
    };
    let Some(runs) = value["workflow_runs"].as_array() else {
        return String::new();
    };
    let on_branch = |r: &Value| branch.is_none_or(|b| r["head_branch"] == b);
    match forge {
        Forge::GitHub => runs
            .iter()
            .filter(|r| on_branch(r))
            .filter_map(|r| r["conclusion"].as_str())
            .find(|c| !matches!(*c, "skipped" | "cancelled"))
            .unwrap_or_default()
            .to_owned(),
        Forge::Forgejo => {
            let tasks: Vec<&Value> = runs
                .iter()
                .filter(|r| r["workflow_id"] == workflow && on_branch(r))
                .collect();
            let mut numbers: Vec<i64> = tasks
                .iter()
                .filter_map(|r| r["run_number"].as_i64())
                .collect();
            numbers.sort_unstable();
            numbers.dedup();
            for number in numbers.iter().rev() {
                let statuses: Vec<&str> = tasks
                    .iter()
                    .filter(|r| r["run_number"].as_i64() == Some(*number))
                    .filter_map(|r| r["status"].as_str())
                    .collect();
                if statuses
                    .iter()
                    .any(|s| matches!(*s, "running" | "waiting" | "blocked"))
                {
                    continue;
                }
                if statuses.contains(&"failure") {
                    return "failure".to_owned();
                }
                if statuses.contains(&"success") {
                    return "success".to_owned();
                }
            }
            String::new()
        }
    }
}

/// Reads the last conclusion of a workflow from the forge of the job, or `None` without a token and a repository.
/// The token stays out of the process list.
pub fn fetch_conclusion(workflow: &str, branch: Option<&str>) -> Option<String> {
    let token = variable("GITHUB_TOKEN")?;
    let repository = variable("GITHUB_REPOSITORY")?;
    let api = variable("GITHUB_API_URL").unwrap_or_else(|| "https://api.github.com".to_owned());
    let forge = Forge::of(&api);
    let api = api.trim_end_matches('/');
    let url = match forge {
        Forge::GitHub => {
            let filter = branch.map_or_else(String::new, |b| format!("&branch={b}"));
            format!(
                "{api}/repos/{repository}/actions/workflows/{workflow}/runs?status=completed&per_page=20{filter}"
            )
        }
        Forge::Forgejo => format!("{api}/repos/{repository}/actions/tasks?limit=50"),
    };
    let config = format!(
        "header = {}\n",
        exec::curl_quote(&format!("Authorization: token {token}"))
    );
    // A failed call reads as no conclusion, which differs from a forge that gives no token.
    match exec::curl(&config, &["-sf", "--max-time", "60", &url]) {
        Ok((true, body)) => Some(last_conclusion(forge, &body, workflow, branch)),
        _ => Some(String::new()),
    }
}

/// Whether a pull request may merge while master is red: a fix for master, or a revert.
pub fn exempt(labels: &str, title: &str) -> bool {
    let labelled = labels
        .split([',', '\n', '"', '[', ']', ' '])
        .any(|l| l == "fixes-master");
    let t = title.trim_start().to_ascii_lowercase();
    labelled || t.starts_with("revert")
}

/// `ci-master-green`: fails while the last finished run on master of one of `WORKFLOW_FILES` is red, per the rule that
/// fixes a broken build first. A pull request labelled `fixes-master`, or a revert, passes. A run that cannot be
/// read passes with a warning, so a slow API blocks no merge.
pub fn master_green() -> Result<()> {
    let workflows = variable("WORKFLOW_FILES").context("WORKFLOW_FILES is unset")?;
    let branch = variable("BASE_REF").unwrap_or_else(|| "master".to_owned());
    let labels = variable("LABELS").unwrap_or_default();
    let title = variable("PR_TITLE").unwrap_or_default();
    if exempt(&labels, &title) {
        ok("a fix for master or a revert may merge while master is red");
        summary("✓ A fix for master or a revert. The master-green check passes.")?;
        return Ok(());
    }
    let mut red = Vec::new();
    for workflow in workflows
        .split(',')
        .map(str::trim)
        .filter(|w| !w.is_empty())
    {
        match fetch_conclusion(workflow, Some(&branch)).as_deref() {
            Some("success") => ok(&format!("{workflow}: green on {branch}")),
            Some("") => warn(&format!(
                "{workflow}: no finished run on {branch} could be read. It blocks nothing"
            )),
            Some(other) => red.push(format!("{workflow} ({other})")),
            None => bail!("GITHUB_TOKEN and GITHUB_REPOSITORY are needed to read {workflow}"),
        }
    }
    if red.is_empty() {
        summary(&format!("✓ {branch} is green."))?;
        return Ok(());
    }
    let message = format!(
        "{branch} is red: {}. Fix {branch} first, or label this pull request `fixes-master`.",
        red.join(", ")
    );
    summary(&format!("✗ {message}"))?;
    bail!("{message}")
}

/// The budget of each stage, in minutes, from the `stages:` map of the budget file.
pub fn budgets(text: &str) -> Vec<(String, u64)> {
    let mut out = Vec::new();
    let mut inside = false;
    for line in text.lines() {
        let code = line.split('#').next().unwrap_or_default();
        if code.trim().is_empty() {
            continue;
        }
        if !code.starts_with(' ') {
            inside = code.trim_end() == "stages:";
            continue;
        }
        if let Some((name, minutes)) = code.trim().split_once(':')
            && inside
            && let Ok(minutes) = minutes.trim().parse()
        {
            out.push((name.trim().to_owned(), minutes));
        }
    }
    out
}

const BUDGETS: &str = ".config/stage-budgets.yaml";

/// `ci-stage-start`: records the start of a stage in the job environment, for `ci-stage-budget`.
pub fn stage_start() -> Result<()> {
    let now = exec::output("date", &["+%s"])?;
    let line = format!("STAGE_STARTED_AT={}", now.trim());
    match std::env::var_os("GITHUB_ENV").filter(|v| !v.is_empty()) {
        Some(path) => writeln!(
            fs::OpenOptions::new()
                .append(true)
                .create(true)
                .open(path)?,
            "{line}"
        )?,
        None => println!("{line}"),
    }
    Ok(())
}

/// The verdict on one stage: its duration against its budget.
pub fn verdict(stage: &str, budget: u64, seconds: u64) -> (bool, String) {
    let minutes = seconds.div_ceil(60);
    if minutes > budget {
        (
            false,
            format!(
                "✗ stage `{stage}` took {minutes} min, over its budget of {budget} min. A week over budget is a defect."
            ),
        )
    } else {
        (
            true,
            format!("✓ stage `{stage}` took {minutes} min, inside its budget of {budget} min."),
        )
    }
}

/// `ci-stage-budget <stage>`: reports the duration of a stage against its budget. It never fails the job: an
/// over-budget stage is a warning and a line in the job summary.
pub fn stage_budget(args: &[String]) -> Result<()> {
    let stage = args.first().context("usage: ci-stage-budget <stage>")?;
    let text = fs::read_to_string(BUDGETS).with_context(|| format!("read {BUDGETS}"))?;
    let Some(budget) = budgets(&text)
        .into_iter()
        .find(|(name, _)| name == stage)
        .map(|(_, m)| m)
    else {
        bail!("{BUDGETS} has no budget for stage `{stage}`");
    };
    let Some(started) = variable("STAGE_STARTED_AT").and_then(|v| v.parse::<u64>().ok()) else {
        warn("STAGE_STARTED_AT is unset. Run ci-stage-start first");
        return Ok(());
    };
    let now: u64 = exec::output("date", &["+%s"])?.trim().parse()?;
    let (inside, line) = verdict(stage, budget, now.saturating_sub(started));
    if inside {
        ok(&line[4..]);
    } else {
        println!("::warning::{}", &line[4..]);
    }
    summary(&line)
}

/// Seconds since the epoch of an RFC 3339 time, such as `2027-01-02T03:04:05Z` or `2027-01-02T07:04:05+04:00`.
pub fn epoch(time: &str) -> Option<i64> {
    let (date, rest) = time.split_once('T')?;
    let mut parts = date.split('-').map(str::parse::<i64>);
    let year = parts.next()?.ok()?;
    let month = parts.next()?.ok()?;
    let day = parts.next()?.ok()?;
    let mut clock = rest.get(..8)?.split(':').map(str::parse::<i64>);
    let hours = clock.next()?.ok()?;
    let minutes = clock.next()?.ok()?;
    let seconds = clock.next()?.ok()?;
    let zone = rest[8..].trim_start_matches(|ch: char| ch == '.' || ch.is_ascii_digit());
    let offset = match zone {
        "Z" | "" => 0,
        z => {
            let sign = if z.starts_with('-') { -1 } else { 1 };
            let (zone_hours, zone_minutes) = z.get(1..)?.split_once(':')?;
            sign * (zone_hours.parse::<i64>().ok()? * 3600 + zone_minutes.parse::<i64>().ok()? * 60)
        }
    };
    // The days from the civil date, after Howard Hinnant's algorithm.
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let shifted_month = (month + 9) % 12;
    let day_of_year = (153 * shifted_month + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    Some(days * 86_400 + hours * 3600 + minutes * 60 + seconds - offset)
}

/// The durations in seconds of the finished runs of a workflow since `since`, newest first. They come from the runs
/// API of GitHub, or from the task list of Forgejo. A Forgejo run lasts from its first job start to its last job update.
pub fn durations(forge: Forge, body: &str, workflow: &str, branch: &str, since: i64) -> Vec<i64> {
    let Ok(value) = serde_json::from_str::<Value>(body) else {
        return Vec::new();
    };
    let runs = value["workflow_runs"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let time = |r: &Value, key: &str| r[key].as_str().and_then(epoch);
    let finished = |r: &Value| {
        let s = r["status"].as_str().unwrap_or_default();
        !matches!(
            s,
            "running" | "waiting" | "blocked" | "queued" | "in_progress"
        )
    };
    let mut spans: Vec<(i64, i64)> = Vec::new();
    match forge {
        Forge::GitHub => {
            for r in runs
                .iter()
                .filter(|r| r["head_branch"] == branch && finished(r))
            {
                if let (Some(start), Some(end)) = (time(r, "run_started_at"), time(r, "updated_at"))
                {
                    spans.push((start, end));
                }
            }
        }
        Forge::Forgejo => {
            let mut by_run: std::collections::BTreeMap<i64, (i64, i64, bool)> =
                std::collections::BTreeMap::new();
            for r in runs
                .iter()
                .filter(|r| r["workflow_id"] == workflow && r["head_branch"] == branch)
            {
                let (Some(n), Some(start), Some(end)) = (
                    r["run_number"].as_i64(),
                    time(r, "run_started_at"),
                    time(r, "updated_at"),
                ) else {
                    continue;
                };
                let entry = by_run.entry(n).or_insert((start, end, true));
                entry.0 = entry.0.min(start);
                entry.1 = entry.1.max(end);
                entry.2 &= finished(r);
            }
            spans.extend(by_run.into_values().filter(|v| v.2).map(|v| (v.0, v.1)));
        }
    }
    spans.retain(|(start, _)| *start >= since);
    spans.sort_by_key(|span| std::cmp::Reverse(span.0));
    spans.into_iter().map(|(start, end)| end - start).collect()
}

/// `ci-stage-report <stage>`: reads the runs of `WORKFLOW_FILE` on master over the last week. The stage is a defect
/// when every one of them was over its budget. It never fails the job.
pub fn stage_report(args: &[String]) -> Result<()> {
    let stage = args.first().context("usage: ci-stage-report <stage>")?;
    let workflow = variable("WORKFLOW_FILE").context("WORKFLOW_FILE is unset")?;
    let branch = variable("BASE_REF").unwrap_or_else(|| "master".to_owned());
    let text = fs::read_to_string(BUDGETS).with_context(|| format!("read {BUDGETS}"))?;
    let budget = budgets(&text)
        .into_iter()
        .find(|(name, _)| name == stage)
        .map(|(_, m)| m)
        .with_context(|| format!("{BUDGETS} has no budget for stage `{stage}`"))?;
    let (Some(token), Some(repository)) = (variable("GITHUB_TOKEN"), variable("GITHUB_REPOSITORY"))
    else {
        bail!("GITHUB_TOKEN and GITHUB_REPOSITORY are needed to read {workflow}");
    };
    let api = variable("GITHUB_API_URL").unwrap_or_else(|| "https://api.github.com".to_owned());
    let forge = Forge::of(&api);
    let api = api.trim_end_matches('/');
    let url = match forge {
        Forge::GitHub => format!(
            "{api}/repos/{repository}/actions/workflows/{workflow}/runs?branch={branch}&status=completed&per_page=100"
        ),
        Forge::Forgejo => format!("{api}/repos/{repository}/actions/tasks?limit=200"),
    };
    let config = format!(
        "header = {}\n",
        exec::curl_quote(&format!("Authorization: token {token}"))
    );
    let Ok((true, body)) = exec::curl(&config, &["-sf", "--max-time", "120", &url]) else {
        warn(&format!("the runs of {workflow} could not be read"));
        return Ok(());
    };
    let now: i64 = exec::output("date", &["+%s"])?.trim().parse()?;
    let spans = durations(forge, &body, &workflow, &branch, now - 7 * 86_400);
    let (line, defect) = week_verdict(stage, budget, &spans);
    if defect {
        println!("::warning::{}", &line[4..]);
    } else {
        ok(&line[4..]);
    }
    summary(&line)
}

/// The verdict on a week of runs: a defect only when there are runs and every one is over the budget.
pub fn week_verdict(stage: &str, budget: u64, spans: &[i64]) -> (String, bool) {
    let limit = i64::try_from(budget).unwrap_or(i64::MAX).saturating_mul(60);
    let over = spans.iter().filter(|s| **s > limit).count();
    if spans.is_empty() {
        return (
            format!("✓ stage `{stage}` had no finished run in the last week."),
            false,
        );
    }
    if over == spans.len() {
        return (
            format!(
                "✗ stage `{stage}` was over its budget of {budget} min in all {over} runs of the last week. This is a defect."
            ),
            true,
        );
    }
    (
        format!(
            "✓ stage `{stage}` was over its budget of {budget} min in {over} of {} runs of the last week.",
            spans.len()
        ),
        false,
    )
}

/// The full titles of the tests that passed only on retry, from a Playwright JSON report.
pub fn flaky_titles(report: &Value) -> Vec<String> {
    fn walk(suite: &Value, path: &mut Vec<String>, out: &mut Vec<String>) {
        let title = suite["title"].as_str().unwrap_or_default();
        let pushed = !title.is_empty();
        if pushed {
            path.push(title.to_owned());
        }
        for spec in suite["specs"].as_array().into_iter().flatten() {
            let flaky = spec["tests"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|t| t["status"] == "flaky");
            if flaky {
                let mut full = path.clone();
                full.push(spec["title"].as_str().unwrap_or_default().to_owned());
                out.push(full.join(" › "));
            }
        }
        for child in suite["suites"].as_array().into_iter().flatten() {
            walk(child, path, out);
        }
        if pushed {
            path.pop();
        }
    }
    let mut out = Vec::new();
    for suite in report["suites"].as_array().into_iter().flatten() {
        walk(suite, &mut Vec::new(), &mut out);
    }
    out
}

/// `e2e-flaky [report]`: lists each test that passed only on retry, per the flakiness policy. It never fails the job.
pub fn flaky_report(args: &[String]) -> Result<()> {
    let path = args
        .first()
        .map_or("test/e2e/test-results/results.json", String::as_str);
    let Ok(text) = fs::read_to_string(path) else {
        warn(&format!(
            "{path} does not exist, so no flaky test can be listed"
        ));
        return Ok(());
    };
    let report: Value = serde_json::from_str(&text).with_context(|| format!("parse {path}"))?;
    let titles = flaky_titles(&report);
    if titles.is_empty() {
        ok("no test passed only on retry");
        return summary("✓ No test passed only on retry.");
    }
    let mut text = format!(
        "⚠ {} test(s) passed only on retry. Each one gets an owner and an issue, or the quarantine tag:\n",
        titles.len()
    );
    for title in &titles {
        println!("::warning::flaky: {title}");
        let _ = writeln!(text, "- {title}");
    }
    summary(text.trim_end())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_forge_follows_the_api_url() {
        assert_eq!(Forge::of("https://api.github.com"), Forge::GitHub);
        assert_eq!(
            Forge::of("https://forge.example.org/api/v1"),
            Forge::Forgejo
        );
    }

    #[test]
    fn github_skips_a_skipped_or_cancelled_run() {
        let body = json!({"workflow_runs": [
            {"conclusion": "cancelled", "head_branch": "master"},
            {"conclusion": "skipped", "head_branch": "master"},
            {"conclusion": "failure", "head_branch": "master"},
            {"conclusion": "success", "head_branch": "master"},
        ]})
        .to_string();
        assert_eq!(
            last_conclusion(Forge::GitHub, &body, "e2e.yml", Some("master")),
            "failure"
        );
    }

    #[test]
    fn github_reads_only_the_branch() {
        let body = json!({"workflow_runs": [
            {"conclusion": "failure", "head_branch": "topic"},
            {"conclusion": "success", "head_branch": "master"},
        ]})
        .to_string();
        assert_eq!(
            last_conclusion(Forge::GitHub, &body, "e2e.yml", Some("master")),
            "success"
        );
        assert_eq!(
            last_conclusion(Forge::GitHub, "not json", "e2e.yml", None),
            ""
        );
    }

    #[test]
    fn forgejo_judges_the_newest_finished_run_by_its_jobs() {
        let body = json!({"workflow_runs": [
            {"workflow_id": "e2e.yml", "head_branch": "master", "run_number": 9, "status": "running"},
            {"workflow_id": "e2e.yml", "head_branch": "master", "run_number": 8, "status": "success"},
            {"workflow_id": "e2e.yml", "head_branch": "master", "run_number": 8, "status": "failure"},
            {"workflow_id": "check.yml", "head_branch": "master", "run_number": 10, "status": "success"},
            {"workflow_id": "e2e.yml", "head_branch": "master", "run_number": 7, "status": "success"},
        ]})
        .to_string();
        assert_eq!(
            last_conclusion(Forge::Forgejo, &body, "e2e.yml", Some("master")),
            "failure"
        );
        let green = json!({"workflow_runs": [
            {"workflow_id": "e2e.yml", "head_branch": "master", "run_number": 3, "status": "success"},
            {"workflow_id": "e2e.yml", "head_branch": "master", "run_number": 3, "status": "skipped"},
        ]})
        .to_string();
        assert_eq!(
            last_conclusion(Forge::Forgejo, &green, "e2e.yml", Some("master")),
            "success"
        );
    }

    #[test]
    fn a_fix_or_a_revert_is_exempt() {
        assert!(exempt(r#"["fixes-master","docs"]"#, "fix: a title"));
        assert!(exempt("", "Revert \"feat: a change\""));
        assert!(exempt("", "revert: a change"));
        assert!(!exempt(r#"["docs"]"#, "feat: a change"));
        assert!(!exempt("fixes-master-later", "feat: a change"));
    }

    #[test]
    fn budgets_read_the_stages_map() {
        let text = "# A comment\nstages:\n  commit: 45 # just ci\n  e2e-smoke: 45\n  e2e: 90\nother:\n  x: 1\n";
        assert_eq!(
            budgets(text),
            [
                ("commit".to_owned(), 45),
                ("e2e-smoke".to_owned(), 45),
                ("e2e".to_owned(), 90)
            ]
        );
    }

    #[test]
    fn the_verdict_rounds_up_to_a_minute() {
        assert!(verdict("commit", 45, 45 * 60).0);
        assert!(!verdict("commit", 45, 45 * 60 + 1).0);
    }

    #[test]
    fn epoch_reads_a_zone() {
        assert_eq!(epoch("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(
            epoch("2027-01-02T04:00:00+04:00"),
            epoch("2027-01-02T00:00:00Z")
        );
        assert_eq!(epoch("2027-01-02T00:00:00.123Z"), Some(1_798_848_000));
        assert_eq!(epoch("not a time"), None);
    }

    #[test]
    fn durations_group_forgejo_jobs_into_runs() {
        let body = json!({"workflow_runs": [
            {"workflow_id": "check.yml", "head_branch": "master", "run_number": 2, "status": "success",
             "run_started_at": "2027-01-02T00:00:00Z", "updated_at": "2027-01-02T00:10:00Z"},
            {"workflow_id": "check.yml", "head_branch": "master", "run_number": 2, "status": "success",
             "run_started_at": "2027-01-02T00:01:00Z", "updated_at": "2027-01-02T00:30:00Z"},
            {"workflow_id": "check.yml", "head_branch": "master", "run_number": 3, "status": "running",
             "run_started_at": "2027-01-02T01:00:00Z", "updated_at": "2027-01-02T01:01:00Z"},
        ]})
        .to_string();
        assert_eq!(
            durations(Forge::Forgejo, &body, "check.yml", "master", 0),
            [1800]
        );
        let gh = json!({"workflow_runs": [
            {"head_branch": "master", "status": "completed",
             "run_started_at": "2027-01-02T00:00:00Z", "updated_at": "2027-01-02T00:05:00Z"},
            {"head_branch": "topic", "status": "completed",
             "run_started_at": "2027-01-02T00:00:00Z", "updated_at": "2027-01-02T09:00:00Z"},
        ]})
        .to_string();
        assert_eq!(
            durations(Forge::GitHub, &gh, "check.yml", "master", 0),
            [300]
        );
    }

    #[test]
    fn a_week_is_a_defect_only_when_every_run_is_over() {
        assert!(week_verdict("commit", 1, &[61, 120]).1);
        assert!(!week_verdict("commit", 1, &[61, 30]).1);
        assert!(!week_verdict("commit", 1, &[]).1);
    }

    #[test]
    fn flaky_titles_walk_the_suites() {
        let report = json!({"suites": [{"title": "a.spec.ts", "specs": [
            {"title": "passes", "tests": [{"status": "expected"}]},
            {"title": "retries", "tests": [{"status": "flaky"}]},
        ], "suites": [{"title": "group", "specs": [
            {"title": "inner", "tests": [{"status": "flaky"}]},
        ]}]}]});
        assert_eq!(
            flaky_titles(&report),
            ["a.spec.ts › retries", "a.spec.ts › group › inner"]
        );
    }
}
