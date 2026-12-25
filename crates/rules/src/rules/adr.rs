//! The ADR set: its header, its index, its references, and its section order, per ADR-0001.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use regex::Regex;

use super::Ctx;
use tabkit_core::finding::Finding;
use tabkit_core::markdown::Doc;

static INDEX_ID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\[(\d{4})\]\(").expect("a built-in pattern compiles"));
static NUMBER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\d{4}$").expect("a built-in pattern compiles"));
static SENTENCE_BREAK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\.\s+\S").expect("a built-in pattern compiles"));

struct Set<'a> {
    /// ADR number to path.
    adrs: BTreeMap<String, &'a str>,
    /// Index rows: line, number, and the Decides cell.
    rows: Vec<(usize, String, Option<String>)>,
    reserved: BTreeSet<String>,
}

fn load<'a>(ctx: &'a Ctx<'_>) -> Set<'a> {
    let dir = ctx.cfg.adr.dir.trim_end_matches('/');
    let file = Regex::new(&format!(
        r"^{}/(\d{{4}})-[a-z0-9-]+\.md$",
        regex::escape(dir)
    ))
    .expect("an escaped path compiles");
    let adrs = ctx
        .docs
        .keys()
        .filter_map(|p| file.captures(p).map(|c| (c[1].to_owned(), *p)))
        .collect();
    let mut rows = Vec::new();
    let mut reserved = BTreeSet::new();
    if let Some(index) = ctx.docs.get(ctx.cfg.adr.index.as_str()) {
        for t in &index.tables {
            for r in &t.rows {
                let first = r.cells.first().map_or("", String::as_str);
                if let Some(c) = INDEX_ID.captures(first) {
                    rows.push((
                        r.line,
                        c[1].to_owned(),
                        t.cell(r, "Decides").map(str::to_owned),
                    ));
                } else if t.section.starts_with("Reserved") && NUMBER.is_match(first) {
                    reserved.insert(first.to_owned());
                }
            }
        }
    }
    Set {
        adrs,
        rows,
        reserved,
    }
}

pub fn check(ctx: &Ctx<'_>) -> Vec<Finding> {
    let cfg = &ctx.cfg.adr;
    let set = load(ctx);
    if set.adrs.is_empty() {
        return Vec::new();
    }
    let index = cfg.index.as_str();
    let mut out = Vec::new();
    let indexed: BTreeSet<&str> = set.rows.iter().map(|(_, id, _)| id.as_str()).collect();
    for (id, &path) in &set.adrs {
        let doc = &ctx.docs[path];
        out.extend(header(path, doc, &cfg.header_fields));
        if !indexed.contains(id.as_str()) {
            out.push(Finding::new(
                index,
                0,
                "adr/index",
                format!("ADR-{id} has no row"),
            ));
        }
        if !cfg.sections_exempt.contains(id) {
            out.extend(sections(path, doc, &cfg.sections));
        }
        out.extend(related_exact(ctx, id, path, doc));
        if let Some((line, _)) = doc.header.get("related") {
            for m in doc.mentions.iter().filter(|m| m.line == *line) {
                if let Some(num) = local(m.id.as_str(), &m.before, &cfg.foreign)
                    && !set.adrs.contains_key(num)
                {
                    out.push(Finding::new(
                        path,
                        *line,
                        "adr/related",
                        format!("Related names ADR-{num}, which has no file"),
                    ));
                }
            }
        }
    }
    for (line, id, decides) in &set.rows {
        let Some(&path) = set.adrs.get(id) else {
            out.push(Finding::new(
                index,
                *line,
                "adr/index",
                format!("the row names ADR-{id}, which has no file"),
            ));
            continue;
        };
        let header = ctx.docs[path]
            .header
            .get("decides")
            .map(|(_, v)| v.as_str());
        if let (true, Some(row), Some(header)) = (cfg.index_matches_decides, decides, header)
            && trim(row) != trim(header)
        {
            out.push(Finding::new(
                index,
                *line,
                "adr/index-decides",
                format!("the row does not repeat the Decides line of {path}"),
            ));
        }
    }
    for id in set.reserved.iter().filter(|id| set.adrs.contains_key(*id)) {
        out.push(Finding::new(
            index,
            0,
            "adr/index",
            format!("ADR-{id} is both a file and reserved"),
        ));
    }
    out.extend(references(ctx, &set));
    out.extend(registry(ctx, &set));
    out
}

/// `adr/related-exact`: the Related line lists each ADR that the rest of the ADR cites, once, and no other ADR. A
/// citation is an `ADR-NNNN` mention or a link to an ADR file, with or without an anchor.
fn related_exact(ctx: &Ctx<'_>, id: &str, path: &str, doc: &Doc) -> Vec<Finding> {
    const RULE: &str = "adr/related-exact";
    if !ctx.cfg.enabled(RULE) {
        return Vec::new();
    }
    let foreign = &ctx.cfg.adr.foreign;
    let related_line = doc.header.get("related").map(|(line, _)| *line);
    let dir = path.rsplit_once('/').map_or("", |(d, _)| d);
    let linked = |l: &tabkit_core::markdown::Link| -> Option<String> {
        let name = l.resolved.strip_prefix(dir)?.strip_prefix('/')?;
        let num = name.get(..4).filter(|n| NUMBER.is_match(n))?;
        (name.as_bytes().get(4) == Some(&b'-') && name.ends_with(".md")).then(|| num.to_owned())
    };
    let mut listed: Vec<String> = Vec::new();
    let mut cited: BTreeSet<String> = BTreeSet::new();
    for m in &doc.mentions {
        let Some(num) = local(&m.id, &m.before, foreign) else {
            continue;
        };
        if Some(m.line) == related_line {
            listed.push(num.to_owned());
        } else if num != id {
            cited.insert(num.to_owned());
        }
    }
    for l in &doc.links {
        if Some(l.line) == related_line {
            continue;
        }
        if let Some(num) = linked(l).filter(|n| n != id) {
            cited.insert(num);
        }
    }
    let mut out = Vec::new();
    let Some(line) = related_line else {
        if !cited.is_empty() {
            let list: Vec<String> = cited.iter().map(|n| format!("ADR-{n}")).collect();
            out.push(Finding::new(
                path,
                0,
                RULE,
                format!(
                    "the body cites {}, and the header has no Related line",
                    list.join(", ")
                ),
            ));
        }
        return out;
    };
    let mut seen = BTreeSet::new();
    for num in &listed {
        if !seen.insert(num.as_str()) {
            out.push(Finding::new(
                path,
                line,
                RULE,
                format!("Related lists ADR-{num} twice"),
            ));
        }
        if num == id {
            out.push(Finding::new(
                path,
                line,
                RULE,
                "Related lists the ADR itself",
            ));
        } else if !cited.contains(num) {
            out.push(Finding::new(
                path,
                line,
                RULE,
                format!(
                    "Related lists ADR-{num}, which the body does not cite. Cite it, or remove it"
                ),
            ));
        }
    }
    for num in cited.iter().filter(|n| !seen.contains(n.as_str())) {
        out.push(Finding::new(
            path,
            line,
            RULE,
            format!("the body cites ADR-{num}, which Related does not list"),
        ));
    }
    out
}

/// `adr/registry`: an ADR numbered below 1000 has the number and the slug that the register gives its topic.
fn registry(ctx: &Ctx<'_>, set: &Set<'_>) -> Vec<Finding> {
    let path = ctx.cfg.adr.registry.as_str();
    let Some(register) = ctx.docs.get(path) else {
        return Vec::new();
    };
    let mut slugs: BTreeMap<String, String> = BTreeMap::new();
    for t in &register.tables {
        for r in &t.rows {
            let first = r.cells.first().map_or("", String::as_str);
            if NUMBER.is_match(first)
                && let Some(slug) = t.cell(r, "Slug")
            {
                slugs.insert(first.to_owned(), slug.trim().trim_matches('`').to_owned());
            }
        }
    }
    let mut out = Vec::new();
    for (id, &file) in set.adrs.iter().filter(|(id, _)| id.as_str() < "1000") {
        let name = file.rsplit('/').next().unwrap_or(file);
        let slug = name.trim_end_matches(".md").get(5..).unwrap_or("");
        match slugs.get(id) {
            None => out.push(Finding::new(
                file,
                0,
                "adr/registry",
                format!("ADR-{id} has no row in {path}. Use a number of its topic, or a local number from 1000 up"),
            )),
            Some(want) if want != "*" && want != slug => out.push(Finding::new(
                file,
                0,
                "adr/registry",
                format!("{path} gives ADR-{id} the slug `{want}`"),
            )),
            Some(_) => {}
        }
    }
    out
}

fn header(path: &str, doc: &Doc, fields: &[String]) -> Vec<Finding> {
    let mut out: Vec<_> = fields
        .iter()
        .filter(|f| !doc.header.contains_key(f.as_str()))
        .map(|f| {
            Finding::new(
                path,
                0,
                "adr/header",
                format!("the header has no `{f}` field"),
            )
        })
        .collect();
    if let Some((line, decides)) = doc.header.get("decides")
        && SENTENCE_BREAK.is_match(decides)
    {
        out.push(Finding::new(
            path,
            *line,
            "adr/decides",
            "the Decides line has more than one sentence",
        ));
    }
    if let Some((line, decides)) = doc.header.get("decides")
        && is_list(decides)
    {
        out.push(Finding::new(
            path,
            *line,
            "adr/decides-list",
            "the Decides line lists contents. State the decision as a sentence with a verb",
        ));
    }
    out
}

/// A Decides line is a list of contents when it has three or more items of at most three words each, such as
/// `The git hooks, commit checks, labels, and CI gate.`
fn is_list(decides: &str) -> bool {
    let mut items: Vec<&str> = trim(decides).split(',').map(str::trim).collect();
    if let Some(last) = items.pop() {
        let last = last
            .strip_prefix("and ")
            .or_else(|| last.strip_prefix("or "))
            .unwrap_or(last);
        items.extend(last.split(" and ").flat_map(|i| i.split(" or ")));
    }
    items.len() >= 3 && items.iter().all(|i| i.split_whitespace().count() <= 3)
}

fn sections(path: &str, doc: &Doc, order: &[String]) -> Vec<Finding> {
    let present: Vec<&str> = doc
        .headings
        .iter()
        .filter(|h| h.level == 2)
        .map(|h| h.text.as_str())
        .collect();
    let known: Vec<&str> = present
        .iter()
        .copied()
        .filter(|s| order.iter().any(|o| o == s))
        .collect();
    let expected: Vec<&str> = order
        .iter()
        .map(String::as_str)
        .filter(|o| known.contains(o))
        .collect();
    let mut out = Vec::new();
    if known != expected {
        out.push(Finding::new(
            path,
            0,
            "adr/sections",
            format!("the sections are out of order: {}", known.join(", ")),
        ));
    }
    if order.last().is_some_and(|l| l == "Rules") && present.last().is_some_and(|l| *l != "Rules") {
        out.push(Finding::new(
            path,
            0,
            "adr/sections",
            "the last section is not Rules",
        ));
    }
    out
}

/// Every `ADR-NNNN` in a reader document names a file or a reserved number.
fn references(ctx: &Ctx<'_>, set: &Set<'_>) -> Vec<Finding> {
    let Ok(readers) = tabkit_core::config::Paths::new(&ctx.cfg.adr.reader_paths) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (&path, doc) in ctx.docs.iter().filter(|(p, _)| readers.matches(p)) {
        for m in &doc.mentions {
            let Some(num) = local(&m.id, &m.before, &ctx.cfg.adr.foreign) else {
                continue;
            };
            if !set.adrs.contains_key(num) && !set.reserved.contains(num) {
                out.push(Finding::new(
                    path,
                    m.line,
                    "adr/reference",
                    format!("ADR-{num} is neither a file nor reserved"),
                ));
            }
        }
    }
    out
}

/// The number of a local ADR mention, or `None` for another identifier or another repository's ADR.
fn local<'m>(id: &'m str, before: &str, foreign: &[String]) -> Option<&'m str> {
    let num = id.strip_prefix("ADR-")?;
    (!foreign.iter().any(|f| f.eq_ignore_ascii_case(before))).then_some(num)
}

fn trim(s: &str) -> &str {
    s.trim().trim_end_matches('.')
}

#[cfg(test)]
mod tests {
    use super::is_list;

    #[test]
    fn decides_lists() {
        assert!(is_list(
            "The git hooks, commit checks, secret scan, issue conventions, labels, and CI gate."
        ));
        assert!(is_list("Go, Bun and Nix."));
        assert!(!is_list("One rule holds."));
        assert!(!is_list(
            "Each service owns its schema, its migrations, and its database role."
        ));
        assert!(!is_list(
            "One repository-wide CalVer line derived from Conventional Commits, with SemVer reserved for anything published."
        ));
    }
}
