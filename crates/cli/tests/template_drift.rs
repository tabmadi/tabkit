//! Runs `tabkit template-drift` on a template with a history of three commits. A copy that matches the pin passes,
//! and a stale copy fails with each state that the check knows.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .expect("git runs");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn write(dir: &Path, files: &[(&str, &str)]) {
    for (path, text) in files {
        let file = dir.join(path);
        std::fs::create_dir_all(file.parent().expect("a parent")).expect("a writable dir");
        std::fs::write(file, text).expect("a writable file");
    }
}

fn commit(dir: &Path, message: &str) -> String {
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "--quiet", "-m", message]);
    git(dir, &["rev-parse", "HEAD"])
}

fn repo(dir: &Path) {
    std::fs::create_dir_all(dir).expect("a writable dir");
    git(dir, &["init", "--quiet", "--initial-branch=master"]);
}

/// A project at `dir` with these files and a `flake.lock` that pins `rev`.
fn project(dir: &Path, rev: &str, files: &[(&str, &str)]) {
    repo(dir);
    write(dir, files);
    let lock = format!(
        r#"{{"nodes":{{"template":{{"locked":{{"rev":"{rev}"}},"original":{{"type":"github","owner":"o","repo":"r"}}}}}}}}"#
    );
    write(dir, &[("flake.lock", &lock)]);
    commit(dir, "project");
}

fn drift(root: &Path, source: &Path, args: &[&str]) -> (Output, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_tabkit"))
        .arg("template-drift")
        .arg("--root")
        .arg(root)
        .arg("--source")
        .arg(source)
        .args(["--name", "Example=Acme"])
        .args(args)
        .output()
        .expect("tabkit runs");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (out, text)
}

#[test]
fn template_drift() {
    let base: PathBuf =
        std::env::temp_dir().join(format!("tabkit-template-drift-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let tpl = base.join("template");
    repo(&tpl);
    write(
        &tpl,
        &[
            ("a.md", "one\n"),
            ("b.md", "old line\nkeep\n"),
            ("gone.md", "gone\n"),
            ("old.md", "moved\n"),
            ("template/shared.txt", "a.md\n"),
        ],
    );
    let first = commit(&tpl, "first");
    std::fs::remove_file(tpl.join("gone.md")).expect("removable");
    git(&tpl, &["mv", "old.md", "new.md"]);
    write(
        &tpl,
        &[
            ("a.md", "two\n"),
            ("b.md", "keep\nnew line\n"),
            ("c.md", "Made by Example.\n"),
        ],
    );
    let pin = commit(&tpl, "second");
    write(&tpl, &[("a.md", "three\n")]);
    commit(&tpl, "third");

    // A copy that equals the pin, with the project name in place of the template name.
    let clean = base.join("clean");
    project(
        &clean,
        &pin,
        &[
            ("a.md", "two\n"),
            ("b.md", "keep\nnew line\n"),
            ("new.md", "moved\n"),
            ("c.md", "Made by Acme.\n"),
            ("src/own.md", "the project's own file\n"),
        ],
    );
    let (out, text) = drift(&clean, &tpl, &[]);
    assert!(out.status.success(), "a clean copy passes:\n{text}");
    assert!(text.contains("Current 4,"), "{text}");
    assert!(text.contains("project only 2."), "{text}");

    // The same copy against the newest commit has one file to update.
    let (out, text) = drift(&clean, &tpl, &["--to", "HEAD"]);
    assert_eq!(out.status.code(), Some(1), "{text}");
    assert!(
        text.contains(
            "Equal the pinned version. The target changed them: 1\n  a.md: 1 newer versions"
        ),
        "{text}"
    );

    // A stale copy whose pin names the second commit, while its files come from the first.
    let stale = base.join("stale");
    project(
        &stale,
        &pin,
        &[
            ("a.md", "one\n"),
            ("b.md", "old line\nkeep\nmine\n"),
            ("gone.md", "gone\n"),
            ("old.md", "moved\n"),
        ],
    );
    let (out, text) = drift(&stale, &tpl, &[]);
    assert_eq!(out.status.code(), Some(1), "a stale copy fails:\n{text}");
    let short = &first[..8];
    for want in [
        format!("a.md: equals {short} of "),
        "b.md: closest to ".to_owned(),
        "removed: old line".to_owned(),
        "c.md: added in ".to_owned(),
        "gone.md: deleted in ".to_owned(),
        "old.md: now new.md".to_owned(),
        "✗ 5 template files need a look.".to_owned(),
    ] {
        assert!(text.contains(&want), "the report holds {want:?}:\n{text}");
    }

    assert!(
        !text.contains("new.md: added in"),
        "a rename is not also a missing file:\n{text}"
    );

    // A path that the project keeps on purpose is not a finding.
    let (_, text) = drift(&stale, &tpl, &["--keep", "c.md"]);
    assert!(text.contains("c.md: added in"), "{text}");
    assert!(text.contains(", kept by the project"), "{text}");
    assert!(text.contains("✗ 4 template files need a look."), "{text}");

    let _ = std::fs::remove_dir_all(&base);
}
