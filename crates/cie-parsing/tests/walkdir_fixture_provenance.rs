// Vendored walkdir fixture provenance (Phase 3 note).
// Recomputes git blob IDs of vendored source files and compares to the pinned upstream commit.
// This guards against accidental fixture drift.

use std::path::PathBuf;
use std::process::Command;

fn workspace_root() -> PathBuf {
    // Avoid canonicalize(): it yields `\\?\` verbatim paths on Windows, which
    // native tools like `git` cannot open.
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

#[test]
fn vendored_walkdir_blob_ids_match_pinned_commit() {
    // Pinned upstream: https://github.com/BurntSushi/walkdir commit 4f26be4d450910916ea11533b2efc52b9a6483bc (tag 2.5.0)
    // We vendor the full source tree except the upstream .github/ and .gitignore
    // (not needed for parsing/indexing benchmarks). Those omissions are asserted below.
    let vendored: &[(&str, &str)] = &[
        ("Cargo.toml", "e9df650eec8ecb0a01525ba17f5ad30dedeeefc6"),
        ("COPYING", "bb9c20a094e41b7632d63bcff20c0b4b95e80777"),
        ("LICENSE-MIT", "3b0a5dc09c1e16357459ddc9182a50f360f3cdba"),
        ("README.md", "14bd4a9d26a4a141b197ac6338b933ff25933556"),
        ("UNLICENSE", "68a49daad8ff7e35068f2b7a97d643aab440eaec"),
        ("compare/nftw.c", "7d36e2fdf4082e6c1147712907bd3e50c760f649"),
        (
            "compare/walk.py",
            "303d323e246e39d8682a13851975821c468e627f",
        ),
        ("rustfmt.toml", "aa37a218b97e5f6ad37a74a62b50727279a5e460"),
        ("src/dent.rs", "adf54f7393902e1fb3373bee3c74967e52742192"),
        ("src/error.rs", "3342d9b75620fe1f0ae7f529f7155771570bae06"),
        ("src/lib.rs", "4b96df4be589e759fb54ed1c7c0e099c210511f8"),
        (
            "src/tests/mod.rs",
            "ebf952dfc55313eeb38da056ce0f8d45b10f5772",
        ),
        (
            "src/tests/recursive.rs",
            "e415b91824d626f42ac8130e0d3ccf531882f1b7",
        ),
        (
            "src/tests/util.rs",
            "fdf06f555e345da2445d82034891dffa786f0178",
        ),
        ("src/util.rs", "b9fcad8bf2d7574efb9d269467139ae02c0a233c"),
        (
            "walkdir-list/Cargo.toml",
            "f4e9c06f447a062fec9b837dabe1fe4f91647c30",
        ),
        (
            "walkdir-list/main.rs",
            "5b7f7fbe8ed7164b9eced2ba74bbb3470ffad282",
        ),
    ];
    let intentionally_not_vendored: &[(&str, &str)] = &[
        (
            ".github/workflows/ci.yml",
            "12621cfb52d615f7131ab24792549dc61ea2fdd9",
        ),
        (".gitignore", "d63756d285dd799ac5668ae3c0ff3490724a9916"),
    ];

    let root = workspace_root().join("tests/benchmark/walkdir");
    for (rel, expected_blob) in vendored {
        let path = root.join(rel).components().collect::<PathBuf>();
        assert!(path.exists(), "vendored fixture missing: {rel}");
        // Default git clean filters apply .gitattributes EOL normalization (LF),
        // matching the upstream git blob regardless of checkout autocrlf settings.
        let out = Command::new("git")
            .args(["hash-object", "--"])
            .arg(&path)
            .output()
            .unwrap_or_else(|e| panic!("git hash-object failed for {rel}: {e}"));
        assert!(
            out.status.success(),
            "git hash-object failed for {rel}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let got = String::from_utf8(out.stdout).unwrap().trim().to_owned();
        assert_eq!(&got, expected_blob, "blob id drift for vendored file {rel}");
    }

    for (rel, _expected_blob) in intentionally_not_vendored {
        let path = root.join(rel);
        assert!(
            !path.exists(),
            "file {rel} was unexpectedly vendored; update this test with its pinned blob id"
        );
    }
}

#[test]
fn rename_snapshots_match_upstream_commits() {
    // Blob IDs from the parent (before) and child (after) commits in the README.
    let snapshots = [
        (
            "rename-1-tests/before/src/tests.rs",
            "86f09f4db8a1afa30b8788e13c20f4fb262ef372",
        ),
        (
            "rename-1-tests/after/src/tests/mod.rs",
            "60b8de9bdd0d2098570a3c67783fee091179ccde",
        ),
        (
            "rename-1-tests/after/src/tests/old.rs",
            "72649ff7ee3a717c68eed87df8028fcbd56d45c3",
        ),
        (
            "rename-2-unix-metadata/before/src/os/unix/mod.rs",
            "e958e3e5e1673c877a948d9f7694077e5ed31121",
        ),
        (
            "rename-2-unix-metadata/before/src/os/unix/metadata.rs",
            "b65267b11daa47b81842616dab1eba583da7ea98",
        ),
        (
            "rename-2-unix-metadata/before/src/os/unix/metadata/linux.rs",
            "674e0d2a2454d9290b774a14cea02ca9717e7d26",
        ),
        (
            "rename-2-unix-metadata/after/src/os/unix/mod.rs",
            "e958e3e5e1673c877a948d9f7694077e5ed31121",
        ),
        (
            "rename-2-unix-metadata/after/src/os/unix/metadata/mod.rs",
            "2893e98f0bc1ae45a21c68dbd1ffc926f82a7c6c",
        ),
        (
            "rename-2-unix-metadata/after/src/os/unix/metadata/common.rs",
            "74ccc6e698fdc467108083fa4c233f0d6f23a4a0",
        ),
        (
            "rename-2-unix-metadata/after/src/os/unix/metadata/statx.rs",
            "674e0d2a2454d9290b774a14cea02ca9717e7d26",
        ),
    ];
    let root = workspace_root().join("tests/benchmark/walkdir/renames");
    let out = Command::new("git")
        .args(["hash-object", "--"])
        .args(snapshots.iter().map(|(path, _)| root.join(path)))
        .output()
        .expect("run git hash-object");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8(out.stdout).expect("utf-8");
    let actual: Vec<_> = snapshots
        .iter()
        .map(|(path, _)| *path)
        .zip(stdout.lines())
        .collect();
    assert_eq!(actual, snapshots);
}
