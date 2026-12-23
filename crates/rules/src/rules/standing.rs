//! `docs/security-standing`: the security standing table has the same rows and columns in every repo, and every
//! cell holds one of its allowed values. So a reader compares repos row by row, and a gap cannot hide.

use std::sync::LazyLock;

use anyhow::Result;
use regex::Regex;

use super::Ctx;
use tabkit_core::finding::Finding;
use tabkit_core::markdown::Doc;

const RULE: &str = "docs/security-standing";
const DEFAULT_PATH: &str = "docs/reference/security-standing.md";

const COLUMNS: [&str; 6] = ["Area", "Applies", "Target", "Status", "Evidence", "Checked"];

/// The 17 chapters of OWASP ASVS 5.0, then the areas outside it, in this order.
pub const AREAS: [&str; 24] = [
    "V1 Encoding and Sanitization",
    "V2 Validation and Business Logic",
    "V3 Web Frontend Security",
    "V4 API and Web Service",
    "V5 File Handling",
    "V6 Authentication",
    "V7 Session Management",
    "V8 Authorization",
    "V9 Self-contained Tokens",
    "V10 OAuth and OIDC",
    "V11 Cryptography",
    "V12 Secure Communication",
    "V13 Configuration",
    "V14 Data Protection",
    "V15 Secure Coding and Architecture",
    "V16 Security Logging and Error Handling",
    "V17 WebRTC",
    "Supply chain",
    "Repository secrets",
    "Platform and runtime hardening",
    "Threat model",
    "Detection and response",
    "Agent actions outside the repo",
    "Outside assessment",
];

const STATUS: [&str; 5] = [
    "met",
    "met with a stated exception",
    "gap",
    "not checked",
    "does not apply",
];

static DATE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\d{4}-\d{2}-\d{2}$").expect("a built-in pattern compiles"));
static MARKUP: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[`*]").expect("a built-in pattern compiles"));

pub fn check(ctx: &Ctx<'_>) -> Result<Vec<Finding>> {
    if !ctx.cfg.enabled(RULE) {
        return Ok(Vec::new());
    }
    let path = ctx
        .cfg
        .option_str(RULE, "path")?
        .unwrap_or_else(|| DEFAULT_PATH.to_owned());
    let Some(doc) = ctx.docs.get(path.as_str()) else {
        return Ok(Vec::new());
    };
    Ok(problems(doc)
        .into_iter()
        .map(|(line, message)| Finding::new(&path, line, RULE, message))
        .collect())
}

fn plain(cell: &str) -> String {
    MARKUP.replace_all(cell, "").trim().to_owned()
}

/// Every problem of the standing table, with its line.
pub fn problems(doc: &Doc) -> Vec<(usize, String)> {
    let Some(table) = doc
        .tables
        .iter()
        .find(|t| t.columns.first().map(String::as_str) == Some("Area"))
    else {
        return vec![(
            0,
            format!("no table with the columns {}", COLUMNS.join(", ")),
        )];
    };
    if table.columns != COLUMNS {
        return vec![(0, format!("the columns are not {}", COLUMNS.join(", ")))];
    }
    let mut out = Vec::new();
    let areas: Vec<String> = table.rows.iter().map(|r| plain(&r.cells[0])).collect();
    if areas != AREAS {
        let missing: Vec<&str> = AREAS
            .iter()
            .copied()
            .filter(|a| !areas.iter().any(|x| x == a))
            .collect();
        let extra: Vec<&str> = areas
            .iter()
            .map(String::as_str)
            .filter(|x| !AREAS.contains(x))
            .collect();
        let message = if missing.is_empty() && extra.is_empty() {
            "the rows are not in the order of the standard set".to_owned()
        } else {
            format!(
                "missing rows: [{}], unknown rows: [{}]",
                missing.join(", "),
                extra.join(", ")
            )
        };
        out.push((0, message));
    }
    for row in &table.rows {
        let cell = |c: &str| table.cell(row, c).map(plain).unwrap_or_default();
        let (area, applies, target, status, evidence, checked) = (
            cell("Area"),
            cell("Applies"),
            cell("Target"),
            cell("Status"),
            cell("Evidence"),
            cell("Checked"),
        );
        let mut bad = |m: String| out.push((row.line, format!("{area}: {m}")));
        let applies_yes = applies == "yes";
        let applies_valid = applies_yes || applies.starts_with("no. ");
        if !applies_valid {
            bad("Applies is `yes`, or `no.` and the reason".to_owned());
        }
        if target.is_empty() {
            bad("Target is a level that an ADR claims, or `not claimed`".to_owned());
        } else if applies_valid && !applies_yes && target != "not claimed" {
            bad("a row that does not apply claims no target".to_owned());
        }
        if !STATUS.contains(&status.as_str()) {
            bad(format!("Status is one of: {}", STATUS.join(", ")));
        } else if applies_valid && applies_yes == (status == "does not apply") {
            bad("Status is `does not apply` exactly when Applies is `no`".to_owned());
        }
        let examined = matches!(
            status.as_str(),
            "met" | "met with a stated exception" | "gap"
        );
        if evidence.is_empty() || (examined && evidence == "none") {
            bad("Evidence names the ADR, test, or check that shows the status".to_owned());
        }
        if checked != "never" && checked != "continuous" && !DATE.is_match(&checked) {
            bad("Checked is a date, `continuous`, or `never`".to_owned());
        } else if examined && checked == "never" {
            bad("a status that someone examined has a date, or `continuous`".to_owned());
        } else if !examined && checked != "never" {
            bad("a row that nobody examined is checked `never`".to_owned());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use tabkit_core::markdown;

    fn table(rows: &[String]) -> String {
        format!(
            "# Security standing\n\n| Area | Applies | Target | Status | Evidence | Checked |\n| --- | --- | --- | --- | --- | --- |\n{}\n",
            rows.join("\n")
        )
    }

    fn all(row: &str) -> Vec<String> {
        AREAS.iter().map(|a| format!("| {a} | {row} |")).collect()
    }

    fn messages(text: &str) -> Vec<String> {
        problems(&markdown::parse("s.md", text))
            .into_iter()
            .map(|(_, m)| m)
            .collect()
    }

    #[test]
    fn a_full_table_passes() {
        for row in [
            "yes | not claimed | not checked | none | never",
            "no. No web surface | not claimed | does not apply | none | never",
            "yes | ASVS L2, per ADR-0304 | met | `lint-secrets` in CI | continuous",
        ] {
            assert_eq!(messages(&table(&all(row))), Vec::<String>::new(), "{row}");
        }
    }

    #[test]
    fn a_missing_row_is_named() {
        let mut rows = all("yes | not claimed | not checked | none | never");
        rows.remove(16);
        assert_eq!(
            messages(&table(&rows)),
            ["missing rows: [V17 WebRTC], unknown rows: []"]
        );
    }

    #[test]
    fn each_cell_holds_an_allowed_value() {
        for (row, want) in [
            (
                "maybe | not claimed | not checked | none | never",
                "Applies is",
            ),
            (
                "no. No web | ASVS L1 | does not apply | none | never",
                "claims no target",
            ),
            (
                "yes | not claimed | done | none | never",
                "Status is one of",
            ),
            (
                "yes | not claimed | does not apply | none | never",
                "exactly when",
            ),
            (
                "yes | not claimed | met | none | 2026-12-23",
                "Evidence names",
            ),
            ("yes | not claimed | met | ADR-0202 | never", "has a date"),
            (
                "yes | not claimed | not checked | none | continuous",
                "checked `never`",
            ),
            (
                "yes | not claimed | not checked | none | soon",
                "Checked is",
            ),
        ] {
            let got = messages(&table(&all(row)));
            assert_eq!(got.len(), AREAS.len(), "{row}: {got:?}");
            assert!(got[0].contains(want), "{row}: {got:?}");
        }
    }

    #[test]
    fn a_wrong_header_is_one_finding() {
        let text = "| Area | Applies | Status |\n| --- | --- | --- |\n| V1 Encoding and Sanitization | yes | met |\n";
        assert_eq!(
            messages(text),
            ["the columns are not Area, Applies, Target, Status, Evidence, Checked"]
        );
    }
}
