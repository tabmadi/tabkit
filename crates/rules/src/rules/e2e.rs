//! `e2e/quarantine-issue`: a quarantined end-to-end test names the issue that tracks its fix, per the flakiness
//! policy of a platform. A quarantine with no issue is a test that nobody fixes.

use std::sync::LazyLock;

use regex::Regex;

use super::Ctx;
use tabkit_core::finding::Finding;

const QUARANTINE: &str = "e2e/quarantine-issue";
/// The most lines after the tag where the issue may stand, as in a `tag` and an `annotation` of one test. The
/// window also ends at the body of the test, so the issue of the next test never counts.
const WINDOW: usize = 4;

static ISSUE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"issues/[0-9]+").expect("a built-in pattern compiles"));

pub fn check(ctx: &Ctx<'_>) -> Vec<Finding> {
    if !ctx.cfg.enabled(QUARANTINE) {
        return Vec::new();
    }
    let mut out = Vec::new();
    for path in ctx.files().filter(|f| {
        (f.ends_with(".spec.ts") || f.ends_with(".test.ts")) && !f.contains("node_modules/")
    }) {
        let Some(text) = ctx.repo.read(path) else {
            continue;
        };
        let lines: Vec<&str> = text.lines().collect();
        for (i, line) in lines.iter().enumerate() {
            if !line.contains("@quarantine") || line.trim_start().starts_with("//") {
                continue;
            }
            let end = (i + 1 + WINDOW).min(lines.len());
            let body = lines[i..end]
                .iter()
                .position(|l| l.contains("async") || l.contains("=>"))
                .map_or(end, |p| i + p + 1);
            if !lines[i..body].iter().any(|l| ISSUE.is_match(l)) {
                out.push(Finding::new(
                    path,
                    i + 1,
                    QUARANTINE,
                    "a quarantined test names no issue. Add an `issue` annotation with the URL of its open issue",
                ));
            }
        }
    }
    out
}
