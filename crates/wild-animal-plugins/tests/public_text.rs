//! No tracked text file names the private working setup of the machine this fork is worked on.
//!
//! The repository is public. Its text carries the DAW, never the names of the hooks, mods and
//! tools of the private setup it is developed in. Every file git tracks, and every untracked file
//! it does not ignore (so a new file is read before it is added), is read; a file with a NUL byte
//! is binary and is not read (as `git grep -I` has it), a tracked path absent from the working
//! tree has no text to read, and this file, which holds the word list, is exempt by path. The
//! match ignores case. Every hit is reported as `path:line`. It lives in our crate, so `cargo test -p
//! wild-animal-plugins` runs it.

use std::path::{Path, PathBuf};
use std::process::Command;

const PRIVATE_MACHINERY: &[&str] = &[
    ".fluxtech-outside",
    "dangerouslyDisableSandbox",
    "sandbox-hatch-gate",
    "bash-shape-guard",
    "fluxtech-meta",
    "mirror install-guards",
    "install-checkout",
    "permission-triage",
    "guardrail/inbox",
    "cache-keeper",
];
const EXEMPT: &[&str] = &["crates/wild-animal-plugins/tests/public_text.rs"];

fn repo_root() -> PathBuf {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    root.canonicalize().unwrap_or_else(|e| panic!("the workspace root {} cannot be resolved: {e}", root.display()))
}

fn tracked_files(root: &Path) -> Vec<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["ls-files", "-z", "--cached", "--others", "--exclude-standard"])
        .output()
        .unwrap_or_else(|e| panic!("git ls-files could not start in {}: {e}", root.display()));
    assert!(out.status.success(), "git ls-files failed in {}: {}", root.display(), String::from_utf8_lossy(&out.stderr));
    let mut names: Vec<String> = out
        .stdout
        .split(|b| *b == 0)
        .filter(|n| !n.is_empty())
        .map(|n| String::from_utf8(n.to_vec()).expect("a tracked path that is not UTF-8"))
        .collect();
    names.sort();
    names
}

#[test]
fn no_tracked_text_names_the_private_setup() {
    let root = repo_root();
    let mut hits = Vec::new();
    for rel in tracked_files(&root) {
        let path = root.join(&rel);
        if EXEMPT.contains(&rel.as_str()) || path.is_symlink() || !path.is_file() {
            continue;
        }
        let data = std::fs::read(&path).unwrap_or_else(|e| panic!("{rel}: {e}"));
        if data.contains(&0) {
            continue;
        }
        let Ok(text) = String::from_utf8(data) else {
            hits.push(format!("{rel}: a text file that is not UTF-8 cannot be checked"));
            continue;
        };
        for (number, line) in text.lines().enumerate() {
            let lowered = line.to_lowercase();
            let named: Vec<String> = PRIVATE_MACHINERY.iter().filter(|w| lowered.contains(&w.to_lowercase())).map(|w| format!("{w:?}")).collect();
            if !named.is_empty() {
                hits.push(format!("{rel}:{}: names {}", number + 1, named.join(", ")));
            }
        }
    }
    assert!(hits.is_empty(), "public text names the private working setup:\n{}", hits.join("\n"));
}
