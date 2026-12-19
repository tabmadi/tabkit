//! `gen/deferred-components`: the deferred components of the deferral register, from the table that lists them in the
//! source document. The source keeps each component once, so the two documents cannot drift apart.

use std::fmt::Write as _;
use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;

use anyhow::{Context, Result, bail};
use regex::Regex;

use super::Output;
use tabkit_core::config::Config;
use tabkit_core::repo::Repo;

const ID: &str = "gen/deferred-components";
const BEGIN: &str = "<!-- deferred-components:begin -->";
const END: &str = "<!-- deferred-components:end -->";
/// The source columns that the register shows, in its order, with the header that the register gives each one.
const COLUMNS: [(&str, &str); 4] = [
    ("Swap", "Deferred"),
    ("Trigger to adopt", "Trigger"),
    ("Watched by", "Watched by"),
    ("Owner", "Owner"),
];

static LINK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\]\(([^)#\s]+)(#[^)\s]*)?\)").expect("a built-in pattern compiles")
});

pub fn run(repo: &Repo, cfg: &Config) -> Result<Vec<Output>> {
    let (Some(source_path), Some(doc_path)) =
        (cfg.option_str(ID, "source")?, cfg.option_str(ID, "doc")?)
    else {
        return Ok(Vec::new());
    };
    let source = repo
        .read(&source_path)
        .with_context(|| format!("read {source_path}"))?;
    let doc = repo
        .read(&doc_path)
        .with_context(|| format!("read {doc_path}"))?;
    let rows = table(between(&source, &source_path)?, &source_path)?;
    let mut block = format!(
        "{BEGIN}\n\n| {} |\n|",
        COLUMNS.map(|(_, header)| header).join(" | ")
    );
    block.push_str(&" --- |".repeat(COLUMNS.len()));
    block.push('\n');
    for row in rows {
        let cells: Vec<String> = row
            .iter()
            .map(|cell| rebase(cell, &source_path, &doc_path))
            .collect();
        let _ = writeln!(block, "| {} |", cells.join(" | "));
    }
    block.push('\n');
    block.push_str(END);
    let start = doc
        .find(BEGIN)
        .with_context(|| format!("{doc_path} has no {BEGIN} marker"))?;
    let end = doc
        .find(END)
        .with_context(|| format!("{doc_path} has no {END} marker"))?
        + END.len();
    let bytes = format!("{}{block}{}", &doc[..start], &doc[end..]).into_bytes();
    Ok(vec![Output {
        path: doc_path,
        bytes,
    }])
}

/// The text between the two markers of a document.
fn between<'a>(text: &'a str, path: &str) -> Result<&'a str> {
    let start = text
        .find(BEGIN)
        .with_context(|| format!("{path} has no {BEGIN} marker"))?
        + BEGIN.len();
    let end = text
        .find(END)
        .with_context(|| format!("{path} has no {END} marker"))?;
    if end < start {
        bail!("{path}: {END} comes before {BEGIN}");
    }
    Ok(&text[start..end])
}

/// The cells of each row, for the columns that the register shows. The component name loses its bold.
fn table(text: &str, path: &str) -> Result<Vec<Vec<String>>> {
    let mut lines = text.lines().map(str::trim).filter(|l| l.starts_with('|'));
    let header = cells(
        lines
            .next()
            .with_context(|| format!("{path}: no table between the markers"))?,
    );
    let index: Vec<usize> = COLUMNS
        .iter()
        .map(|(name, _)| {
            header
                .iter()
                .position(|h| h == name)
                .with_context(|| format!("{path}: the table has no `{name}` column"))
        })
        .collect::<Result<_>>()?;
    let mut rows = Vec::new();
    for line in lines.skip(1) {
        let row = cells(line);
        let mut picked: Vec<String> = index
            .iter()
            .map(|&i| row.get(i).cloned().unwrap_or_default())
            .collect();
        if let Some(first) = picked.first_mut() {
            *first = first.trim_matches('*').to_owned();
        }
        rows.push(picked);
    }
    Ok(rows)
}

/// The trimmed cells of one table row. A pipe inside backticks or after a backslash stays in its cell.
fn cells(line: &str) -> Vec<String> {
    let inner = line.trim().trim_start_matches('|').trim_end_matches('|');
    let mut out = Vec::new();
    let mut cell = String::new();
    let mut code = false;
    let mut chars = inner.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if chars.peek() == Some(&'|') => {
                cell.push('\\');
                cell.push('|');
                chars.next();
            }
            '`' => {
                code = !code;
                cell.push(c);
            }
            '|' if !code => out.push(std::mem::take(&mut cell).trim().to_owned()),
            _ => cell.push(c),
        }
    }
    out.push(cell.trim().to_owned());
    out
}

/// A relative link of the source, as the register reaches the same file.
fn rebase(cell: &str, from: &str, to: &str) -> String {
    let from_dir = Path::new(from).parent().unwrap_or_else(|| Path::new(""));
    let to_dir = Path::new(to).parent().unwrap_or_else(|| Path::new(""));
    LINK.replace_all(cell, |c: &regex::Captures<'_>| {
        let target = &c[1];
        let anchor = c.get(2).map_or("", |m| m.as_str());
        if target.contains(':') {
            return format!("]({target}{anchor})");
        }
        let file = normalise(&from_dir.join(target));
        format!("]({}{anchor})", relative(&file, to_dir).display())
    })
    .into_owned()
}

fn normalise(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

fn relative(file: &Path, dir: &Path) -> PathBuf {
    let dir = normalise(dir);
    let file: Vec<_> = file.components().collect();
    let dir: Vec<_> = dir.components().collect();
    let common = file.iter().zip(&dir).take_while(|(a, b)| a == b).count();
    let mut out = PathBuf::new();
    for _ in common..dir.len() {
        out.push("..");
    }
    for part in &file[common..] {
        out.push(part);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_row_keeps_its_cells_and_its_links_reach_the_same_file() {
        let source = format!(
            "{BEGIN}\n\n| Swap | From Core | Trigger to adopt | Watched by | Owner |\n| --- | --- | --- | --- | --- |\n| **Mimir** | Prometheus | series `a|b` grow | **alert** | [ADR-0500](adr/0500-o.md#x) |\n\n{END}\n"
        );
        let rows = table(between(&source, "s").unwrap(), "s").unwrap();
        assert_eq!(
            rows,
            vec![vec![
                "Mimir",
                "series `a|b` grow",
                "**alert**",
                "[ADR-0500](adr/0500-o.md#x)"
            ]]
        );
        assert_eq!(
            rebase(
                &rows[0][3],
                "docs/operational-surface.md",
                "docs/reference/deferral-register.md"
            ),
            "[ADR-0500](../adr/0500-o.md#x)"
        );
    }

    #[test]
    fn a_missing_column_is_an_error() {
        let source = format!("{BEGIN}\n| Swap | Owner |\n| --- | --- |\n{END}");
        assert!(table(between(&source, "s").unwrap(), "s").is_err());
    }
}
