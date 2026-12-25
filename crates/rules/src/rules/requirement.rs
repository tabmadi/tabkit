//! Behaviour requirements: EARS sentences with IDs in `requirements.md`, each cited by a test. The rules run only
//! when the repository holds a requirements file.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use anyhow::Result;
use regex::Regex;

use super::Ctx;
use tabkit_core::config::Paths;
use tabkit_core::finding::Finding;

static PREFIX_LINE: LazyLock<Regex> = LazyLock::new(|| re(r"^- \*\*Prefix:\*\* (\S+)\s*$"));
static VALID_PREFIX: LazyLock<Regex> = LazyLock::new(|| re(r"^[A-Z]{2,4}$"));
/// A row whose first cell looks like an ID is a requirement. The header and delimiter rows do not match.
static ROW: LazyLock<Regex> = LazyLock::new(|| re(r"^\| ([A-Z]{2,4}-\d{3}) \| (.+) \|\s*$"));
static ID_SHAPED_ROW: LazyLock<Regex> = LazyLock::new(|| re(r"^\| *[A-Z]+-\d+ *\|"));
/// An ID-shaped word. Only a declared prefix counts, so `SHA-256` is not a citation.
static CITATION: LazyLock<Regex> = LazyLock::new(|| re(r"\b([A-Z]{2,4})-(\d{3})\b"));
/// The IDs at the start of a test name, such as `ORD-001` or `ORD-001, ORD-002, and ORD-003`.
static LEADING_IDS: LazyLock<Regex> = LazyLock::new(|| {
    re(r"^[A-Z]{2,4}-\d{3}(?:(?:,\s*and\s+|,\s*|\s+and\s+|\s+)[A-Z]{2,4}-\d{3})*\b")
});
/// An ID in an identifier, where a hyphen cannot stand: `TestORD_001` or `test_ord_001`.
static NAME_ID: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?:^|[^A-Z])([A-Z]{2,4})_(\d{3})(?:\D|$)|(?:^|_)([a-z]{2,4})_(\d{3})(?:_|$)")
});
static GO_STRING: LazyLock<Regex> = LazyLock::new(|| re(r#""((?:\\.|[^"\\\n])*)"|`([^`]*)`"#));
static GO_TEST: LazyLock<Regex> = LazyLock::new(|| re(r"^func (Test[A-Za-z0-9_]*)\("));
/// The title of a Jest, Vitest, Bun, or Playwright test: the first string of `it(`, `test(`, `test.describe(`, or of
/// the call that `it.each(table)` returns.
static TS_TITLE: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r#"(?:\b(?:it|test)(?:\.[A-Za-z]+)*|\))\(\s*(?:"((?:\\.|[^"\\])*)"|'((?:\\.|[^'\\])*)'|`([^`]*)`)"#,
    )
});
/// A Playwright tag, such as `{ tag: ["@ORD-001"] }`.
static TS_TAG: LazyLock<Regex> = LazyLock::new(|| re(r#"["'`]@([A-Z]{2,4}-\d{3})\b"#));
static PY_TEST: LazyLock<Regex> =
    LazyLock::new(|| re(r"^\s*(?:async\s+)?def (test[A-Za-z0-9_]*)\("));
static RS_FN: LazyLock<Regex> =
    LazyLock::new(|| re(r"^\s*(?:pub\s+)?(?:async\s+)?fn ([a-z0-9_]+)\("));
static EARS: LazyLock<Regex> = LazyLock::new(|| re(r"^(The|When|While|If|Where) "));

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("a built-in pattern compiles")
}

struct Requirement<'a> {
    file: &'a str,
    line: usize,
    template: bool,
}

pub fn check(ctx: &Ctx<'_>) -> Result<Vec<Finding>> {
    let cfg = &ctx.cfg.requirements;
    let files = Paths::new(&cfg.files)?;
    let templates = Paths::new(&cfg.template_files)?;
    let mut out = Vec::new();
    let mut prefixes: BTreeMap<String, &str> = BTreeMap::new();
    let mut reqs: BTreeMap<String, Requirement<'_>> = BTreeMap::new();

    for path in ctx
        .files()
        .filter(|f| files.matches(f) && !f.ends_with("/README.md") && *f != "README.md")
    {
        let template = templates.matches(path);
        check_file(ctx, path, template, &mut prefixes, &mut reqs, &mut out);
    }
    if !prefixes.is_empty() {
        check_trace(ctx, &prefixes, &reqs, &mut out)?;
    }
    Ok(out)
}

/// Reads one requirements file into the shared maps.
fn check_file<'a>(
    ctx: &Ctx<'_>,
    path: &'a str,
    template: bool,
    prefixes: &mut BTreeMap<String, &'a str>,
    reqs: &mut BTreeMap<String, Requirement<'a>>,
    out: &mut Vec<Finding>,
) {
    let Some(text) = ctx.repo.read(path) else {
        return;
    };
    let mut prefix: Option<String> = None;
    let mut count = 0;
    for (n, line) in text.lines().enumerate() {
        let at = n + 1;
        if prefix.is_none()
            && let Some(m) = PREFIX_LINE.captures(line)
        {
            let p = m[1].to_owned();
            check_prefix(ctx, path, at, &p, template, prefixes, out);
            prefix = Some(p);
            continue;
        }
        let Some(row) = ROW.captures(line) else {
            if ID_SHAPED_ROW.is_match(line) {
                out.push(Finding::new(
                    path,
                    at,
                    "requirement/row",
                    "write a requirement as one row: `| ABC-001 | sentence |`",
                ));
            }
            continue;
        };
        count += 1;
        let id = row[1].to_owned();
        let sentence = row[2].trim();
        if !prefix
            .as_deref()
            .is_some_and(|p| id.starts_with(&format!("{p}-")))
        {
            out.push(Finding::new(
                path,
                at,
                "requirement/row",
                format!(
                    "{id} does not use the prefix of the file: `{}`",
                    prefix.as_deref().unwrap_or("none")
                ),
            ));
        }
        if sentence.contains(" | ") {
            out.push(Finding::new(
                path,
                at,
                "requirement/row",
                format!("{id} has more than one sentence cell"),
            ));
        }
        if !EARS.is_match(sentence) {
            out.push(Finding::new(
                path,
                at,
                "requirement/ears",
                format!("{id} does not open with an EARS keyword: The, When, While, If, or Where"),
            ));
        }
        if let Some(earlier) = reqs.get(&id) {
            out.push(Finding::new(
                path,
                at,
                "requirement/row",
                format!(
                    "{id} is already defined at {}:{}",
                    earlier.file, earlier.line
                ),
            ));
            continue;
        }
        reqs.insert(
            id,
            Requirement {
                file: path,
                line: at,
                template,
            },
        );
    }
    if prefix.is_none() {
        out.push(Finding::new(
            path,
            0,
            "requirement/prefix",
            "the header has no `- **Prefix:**` line",
        ));
    }
    if count == 0 {
        out.push(Finding::new(
            path,
            0,
            "requirement/empty",
            "the file holds no requirement",
        ));
    }
}

/// Every requirement has a citing test, and every ID that a test cites exists.
fn check_trace(
    ctx: &Ctx<'_>,
    prefixes: &BTreeMap<String, &str>,
    reqs: &BTreeMap<String, Requirement<'_>>,
    out: &mut Vec<Finding>,
) -> Result<()> {
    let cfg = &ctx.cfg.requirements;
    let tests = Paths::new(&cfg.tests)?;

    let mut cited: BTreeSet<String> = BTreeSet::new();
    for path in ctx.files().filter(|f| tests.matches(f)) {
        let Some(text) = ctx.repo.read(path) else {
            continue;
        };
        for (line, id) in citations(path, &text) {
            let prefix = id.split('-').next().unwrap_or_default();
            if !prefixes.contains_key(prefix) || prefix == cfg.template_prefix {
                continue;
            }
            if !reqs.contains_key(&id) {
                out.push(Finding::new(
                    path,
                    line,
                    "requirement/unknown",
                    format!("the test cites {id}, which no requirements file defines"),
                ));
            }
            cited.insert(id);
        }
    }
    for (id, req) in reqs {
        if !req.template && !cited.contains(id) {
            out.push(Finding::new(
                req.file,
                req.line,
                "requirement/untested",
                format!(
                    "{id} has no test that cites it. Write the test, or delete the requirement"
                ),
            ));
        }
    }
    Ok(())
}

/// The IDs that a test file cites, with their lines. A citation counts only where it names a test: the test name,
/// a subtest or table case name that starts with the ID, the comment block directly above a test function, a test
/// title, or a Playwright tag. A mention elsewhere in the file is not a citation.
fn citations(path: &str, text: &str) -> Vec<(usize, String)> {
    let starts: Vec<usize> = std::iter::once(0)
        .chain(text.match_indices('\n').map(|(i, _)| i + 1))
        .collect();
    let line_of = |offset: usize| starts.partition_point(|&s| s <= offset);
    let lines: Vec<&str> = text.lines().collect();
    let mut out = Vec::new();
    match path.rsplit('.').next().unwrap_or_default() {
        "go" => {
            for c in GO_STRING.captures_iter(text) {
                let Some(body) = c.get(1).or_else(|| c.get(2)) else {
                    continue;
                };
                if let Some(run) = LEADING_IDS.find(body.as_str()) {
                    out.extend(ids(run.as_str()).map(|id| (line_of(body.start()), id)));
                }
            }
            for (i, line) in lines.iter().enumerate() {
                if let Some(m) = GO_TEST.captures(line) {
                    out.extend(name_ids(&m[1]).map(|id| (i + 1, id)));
                    out.extend(comment_above(&lines, i, "//", &[]));
                }
            }
        }
        "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" => {
            for c in TS_TITLE.captures_iter(text) {
                let Some(body) = (1..=3).find_map(|g| c.get(g)) else {
                    continue;
                };
                out.extend(ids(body.as_str()).map(|id| (line_of(body.start()), id)));
            }
            for c in TS_TAG.captures_iter(text) {
                if let Some(id) = c.get(1) {
                    out.push((line_of(id.start()), id.as_str().to_owned()));
                }
            }
        }
        "py" => {
            for (i, line) in lines.iter().enumerate() {
                if let Some(m) = PY_TEST.captures(line) {
                    out.extend(name_ids(&m[1]).map(|id| (i + 1, id)));
                    out.extend(comment_above(&lines, i, "#", &["@"]));
                    let doc = lines.get(i + 1).map_or("", |l| l.trim_start());
                    if let Some(rest) = doc
                        .strip_prefix("\"\"\"")
                        .or_else(|| doc.strip_prefix("'''"))
                    {
                        out.extend(ids(rest).map(|id| (i + 2, id)));
                    }
                }
            }
        }
        "rs" => {
            for (i, line) in lines.iter().enumerate() {
                let is_test = lines[..i]
                    .iter()
                    .rev()
                    .map(|l| l.trim_start())
                    .take_while(|l| l.starts_with("#["))
                    .any(|l| l.starts_with("#[test]") || l.ends_with("::test]"));
                if is_test && let Some(m) = RS_FN.captures(line) {
                    out.extend(name_ids(&m[1]).map(|id| (i + 1, id)));
                    out.extend(comment_above(&lines, i, "//", &["#["]));
                }
            }
        }
        _ => {}
    }
    out
}

/// The IDs in a text.
fn ids(text: &str) -> impl Iterator<Item = String> + '_ {
    CITATION.find_iter(text).map(|m| m.as_str().to_owned())
}

/// The IDs in an identifier, such as `TestORD_001` or `test_ord_001`, written with a hyphen.
fn name_ids(name: &str) -> impl Iterator<Item = String> + '_ {
    NAME_ID.captures_iter(name).filter_map(|c| {
        let prefix = c.get(1).or_else(|| c.get(3))?.as_str().to_uppercase();
        let number = c.get(2).or_else(|| c.get(4))?.as_str();
        Some(format!("{prefix}-{number}"))
    })
}

/// The IDs in the comment block directly above line `at`, past the lines that start with a `skip` prefix, such as
/// a decorator or an attribute.
fn comment_above(lines: &[&str], at: usize, marker: &str, skip: &[&str]) -> Vec<(usize, String)> {
    let mut j = at;
    while j > 0
        && skip
            .iter()
            .any(|p| lines[j - 1].trim_start().starts_with(p))
    {
        j -= 1;
    }
    let mut out = Vec::new();
    while j > 0 && lines[j - 1].trim_start().starts_with(marker) {
        out.extend(ids(lines[j - 1]).map(|id| (j, id)));
        j -= 1;
    }
    out
}

fn check_prefix<'a>(
    ctx: &Ctx<'_>,
    path: &'a str,
    line: usize,
    prefix: &str,
    template: bool,
    prefixes: &mut BTreeMap<String, &'a str>,
    out: &mut Vec<Finding>,
) {
    let mut bad =
        |message: String| out.push(Finding::new(path, line, "requirement/prefix", message));
    if !VALID_PREFIX.is_match(prefix) {
        bad(format!(
            "the prefix `{prefix}` is not two to four capital letters"
        ));
    }
    if prefix == ctx.cfg.requirements.template_prefix && !template {
        bad(format!(
            "the file uses the template prefix `{prefix}`. Choose its own prefix"
        ));
    }
    if let Some(other) = prefixes.get(prefix) {
        bad(format!(
            "the prefix `{prefix}` is already declared by {other}"
        ));
    } else {
        prefixes.insert(prefix.to_owned(), path);
    }
}

#[cfg(test)]
mod tests {
    use super::citations;

    fn cited(path: &str, text: &str) -> Vec<String> {
        citations(path, text)
            .into_iter()
            .map(|(_, id)| id)
            .collect()
    }

    #[test]
    fn go_citations() {
        let text = "// ORD-001.\nfunc TestA(t *testing.T) {\n\t// ORD-002 in a body.\n\tt.Run(\"ORD-003 and ORD-004 run\", nil)\n\t_ = \"names ORD-005 inside\"\n}\n\n// ORD-006 is far.\n\nfunc TestORD_007Name(t *testing.T) {}\n";
        assert_eq!(
            cited("a_test.go", text),
            ["ORD-003", "ORD-004", "ORD-001", "ORD-007"]
        );
    }

    #[test]
    fn ts_citations() {
        let text = "// ORD-001 in a comment.\nit(\"ORD-002 works\", () => {});\nit.each(rows)(\"ORD-003 %s\", () => {});\ntest(\"a title\", { tag: [\"@ORD-004\"] }, () => {});\nconst x = \"ORD-005\";\n";
        assert_eq!(cited("a.test.ts", text), ["ORD-002", "ORD-003", "ORD-004"]);
    }

    #[test]
    fn python_and_rust_citations() {
        let py = "# ORD-001.\n@mark.slow\ndef test_ord_002_works():\n    \"\"\"ORD-003 too.\"\"\"\n    x = 'ORD-004'\n";
        assert_eq!(cited("test_a.py", py), ["ORD-002", "ORD-001", "ORD-003"]);
        let rs = "/// ORD-001.\n#[test]\nfn ord_002_works() {\n    let _ = \"ORD-003\";\n}\n";
        assert_eq!(cited("tests/a.rs", rs), ["ORD-002", "ORD-001"]);
    }
}
