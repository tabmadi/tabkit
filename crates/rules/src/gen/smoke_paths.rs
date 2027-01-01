//! `gen/smoke-paths`: the table of integration-point paths in the doc that decides them, from the
//! `[[rules.affected.smoke]]` rows that `tabkit affected` reads. So the doc and the selection cannot differ.

use std::fmt::Write as _;

use anyhow::{Context, Result, bail};

use super::Output;
use crate::affected;
use tabkit_core::config::Config;
use tabkit_core::repo::Repo;

const BEGIN: &str = "<!-- smoke-paths:begin -->";
const END: &str = "<!-- smoke-paths:end -->";

pub fn run(repo: &Repo, cfg: &Config) -> Result<Vec<Output>> {
    let Some(doc_path) = cfg.option_str(affected::ID, "smoke-doc")? else {
        return Ok(Vec::new());
    };
    let rows = affected::smoke_rows(cfg)?;
    if rows.is_empty() {
        bail!("`smoke-doc` is set, and `affected` has no `[[rules.affected.smoke]]` row");
    }
    let doc = repo
        .read(&doc_path)
        .with_context(|| format!("read {doc_path}"))?;
    if !doc.lines().any(|l| l == BEGIN) || !doc.lines().any(|l| l == END) {
        bail!("{doc_path} has no {BEGIN} and {END} markers");
    }
    let missing: Vec<&str> = rows
        .iter()
        .map(|r| r.test.as_str())
        .filter(|t| !repo.has(t))
        .collect();
    if !missing.is_empty() {
        bail!(
            "an integration point names an owner test that does not exist: {}",
            missing.join(", ")
        );
    }
    Ok(vec![Output {
        path: doc_path,
        bytes: splice(&doc, &table(&rows)).into_bytes(),
    }])
}

fn table(rows: &[affected::SmokeRow]) -> String {
    let mut out =
        String::from("| Change under | Integration point | Owner test |\n| --- | --- | --- |\n");
    for row in rows {
        let paths: Vec<String> = row.paths.iter().map(|p| format!("`{p}`")).collect();
        let _ = writeln!(
            out,
            "| {} | {} | `{}` |",
            paths.join(", "),
            row.point.replace('|', r"\|"),
            row.test
        );
    }
    out.trim_end().to_owned()
}

/// Replaces the lines between the markers with a blank line, the table, and a blank line.
fn splice(doc: &str, table: &str) -> String {
    let mut out = String::new();
    let mut skip = false;
    for line in doc.lines() {
        if line == BEGIN {
            let _ = write!(out, "{line}\n\n{table}\n\n");
            skip = true;
            continue;
        }
        if line == END {
            skip = false;
        }
        if !skip {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_lists_each_row() {
        let rows = [affected::SmokeRow {
            paths: vec!["infra/helm/".to_owned(), "infra/local/".to_owned()],
            point: "a chart".to_owned(),
            test: "test/e2e/a.spec.ts".to_owned(),
        }];
        assert_eq!(
            table(&rows),
            "| Change under | Integration point | Owner test |\n| --- | --- | --- |\n\
             | `infra/helm/`, `infra/local/` | a chart | `test/e2e/a.spec.ts` |"
        );
    }

    #[test]
    fn splice_keeps_the_text_around_the_markers() {
        let doc = format!("# A\n\n{BEGIN}\n\nold\n\n{END}\n\nend\n");
        assert_eq!(
            splice(&doc, "new"),
            format!("# A\n\n{BEGIN}\n\nnew\n\n{END}\n\nend\n")
        );
    }
}
