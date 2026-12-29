//! Repository guard: `deepseek-harness-rs` tracks zero JavaScript/TypeScript
//! sources. Web frontend, bundled plugins, runtime kernel scripts, installer
//! script, compat fixtures and JS test harnesses all live in the standalone
//! `deepseek-harness-rs-js` repository and are consumed through `JS_ROOT`.

use std::path::{Path, PathBuf};
use std::process::Command;

const JS_EXTENSIONS: &[&str] = &[
    ".js", ".cjs", ".mjs", ".jsx", ".ts", ".tsx", ".cts", ".mts", ".d.ts",
];

fn repository_root() -> Option<PathBuf> {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let root = manifest.ancestors().nth(3)?.to_path_buf();
    root.join(".git").exists().then_some(root)
}

#[test]
fn repository_tracks_no_javascript_or_typescript_files() {
    let Some(root) = repository_root() else {
        eprintln!("skipped: not running inside a git checkout of deepseek-harness-rs");
        return;
    };
    let output = Command::new("git")
        .arg("-C")
        .arg(&root)
        .args(["ls-files", "-z"])
        .output()
        .expect("git ls-files must run");
    assert!(output.status.success(), "git ls-files failed");
    let listing = String::from_utf8_lossy(&output.stdout);
    let offenders: Vec<&str> = listing
        .split('\0')
        .filter(|path| !path.is_empty())
        .filter(|path| {
            JS_EXTENSIONS
                .iter()
                .any(|extension| path.ends_with(extension))
        })
        .collect();
    assert!(
        offenders.is_empty(),
        "deepseek-harness-rs must not track JS/TS files (they belong in deepseek-harness-rs-js): {offenders:?}"
    );
}
