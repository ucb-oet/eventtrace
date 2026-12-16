// Checks that the macros reject misuse at compile time: each tests/ui/*.rs must fail to compile against the crate, and
// the compiler's output must contain the text on the case's `// expect: ` line.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const EXPECT: &str = "// expect: ";

#[test]
fn misuse_does_not_compile() {
    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut cases: Vec<PathBuf> = fs::read_dir(crate_dir.join("tests/ui"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "rs"))
        .collect();
    cases.sort();
    assert!(!cases.is_empty(), "no cases in tests/ui");

    // One scratch package with each case as a binary, so the crate and its dependencies build once for them all, at
    // the versions in the crate's lockfile.
    let package = Path::new(env!("CARGO_TARGET_TMPDIR")).join("compile_errors");
    fs::create_dir_all(&package).unwrap();
    let mut manifest = format!(
        "[package]\nname = \"compile-errors\"\nedition = \"2024\"\npublish = false\n\n\
         [dependencies]\neventtrace-rs = {{ path = '{}' }}\n\n[workspace]\n",
        crate_dir.display()
    );
    for case in &cases {
        manifest += &format!(
            "\n[[bin]]\nname = \"{}\"\npath = '{}'\n",
            case.file_stem().unwrap().to_str().unwrap(),
            case.display()
        );
    }
    fs::write(package.join("Cargo.toml"), manifest).unwrap();
    fs::copy(crate_dir.join("Cargo.lock"), package.join("Cargo.lock")).unwrap();

    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let mut failures = Vec::new();
    for case in &cases {
        let name = case.file_stem().unwrap().to_str().unwrap();
        let source = fs::read_to_string(case).unwrap();
        let Some(expect) = source.lines().find_map(|line| line.strip_prefix(EXPECT)) else {
            failures.push(format!("{name}: has no `{EXPECT}` line"));
            continue;
        };
        let output = Command::new(&cargo)
            .args(["check", "--quiet", "--color", "never", "--bin", name, "--manifest-path"])
            .arg(package.join("Cargo.toml"))
            .arg("--target-dir")
            .arg(package.join("target"))
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        if output.status.success() {
            failures.push(format!("{name}: compiled, but must not"));
        } else if !stderr.contains(expect) {
            failures.push(format!("{name}: failed without `{expect}`:\n{stderr}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}
