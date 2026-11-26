//! No tracked text file carries a word from a private list: names that must not appear in this
//! public repository.
//!
//! The list is held as digests, so this file names none of its words and is read like every
//! other. Every file git tracks, and every untracked file it does not ignore (so a new file is
//! read before it is added), is read; a file with a NUL byte is binary and is not read (as `git
//! grep -I` has it), and a tracked path absent from the working tree has no text to read. A line
//! is lowercased (ASCII) and cut into tokens, the runs of `a-z`, `0-9`, `_` and `-`; a token whose
//! digest is on the list, or one of whose pieces between `-` and `_` has its digest there, is a
//! hit, reported as `path:line` with the token. A word is added to the list as the FNV-1a 64-bit
//! digest of its lowercase bytes ([`fnv1a64`]); a word must itself be one token. A digest rather
//! than a cryptographic hash: the list only has to name nothing, and the test needs no dependency.
//! It lives in our crate, so `cargo test -p wild-animal-plugins` runs it.

use std::path::{Path, PathBuf};
use std::process::Command;

/// FNV-1a 64-bit digests of the private words, lowercase, one token each.
const PRIVATE_DIGESTS: &[u64] = &[
    0x22ff85b713a19f4e,
    0xe55c98f6b7b351e8,
    0x5b4d97c0b03951d4,
    0x6e4e406fc173f561,
    0x88a70720f07cc637,
    0xb434904b8b0ada11,
    0x4bd30f4457415d33,
    0x6c66bd38836bfea5,
    0xc86c64dc1da52413,
    0xd5389f7593698e89,
    0x3713fb2e5ff56c52,
    0x33d67d4ff1b4521a,
];

/// The FNV-1a 64-bit hash of `bytes`.
fn fnv1a64(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325_u64, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3))
}

fn is_token_byte(b: u8) -> bool {
    b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-'
}

fn is_private(bytes: &[u8]) -> bool {
    PRIVATE_DIGESTS.contains(&fnv1a64(bytes))
}

/// The tokens of `line` (lowercased) that are, or hold as a piece between `-` and `_`, a word
/// whose digest is on the list.
fn private_tokens(line: &str) -> Vec<String> {
    let lowered = line.to_ascii_lowercase();
    lowered
        .as_bytes()
        .split(|b| !is_token_byte(*b))
        .filter(|t| !t.is_empty() && (is_private(t) || t.split(|b| *b == b'-' || *b == b'_').any(is_private)))
        .map(|t| String::from_utf8_lossy(t).into_owned())
        .collect()
}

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
fn no_tracked_text_carries_a_private_word() {
    let root = repo_root();
    let mut hits = Vec::new();
    for rel in tracked_files(&root) {
        let path = root.join(&rel);
        if path.is_symlink() || !path.is_file() {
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
            let named = private_tokens(line);
            if !named.is_empty() {
                hits.push(format!("{rel}:{}: {}", number + 1, named.join(", ")));
            }
        }
    }
    assert!(hits.is_empty(), "public text carries a private word:\n{}", hits.join("\n"));
}
