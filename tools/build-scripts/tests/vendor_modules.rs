//! Runs `scripts/tests/test_vendor_modules.sh` under `cargo test`.
//!
//! The bash suite runs `vendor-go-modules` and `vendor-cargo-modules` with stub
//! `go` and `cargo`, for an empty and a set `--module-dir=`.

use std::path::PathBuf;
use std::process::Command;

#[test]
fn vendor_modules_bash_tests() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let script = manifest_dir.join("scripts/tests/test_vendor_modules.sh");

    assert!(
        script.is_file(),
        "test_vendor_modules.sh not found at {}",
        script.display(),
    );

    let output = Command::new("bash")
        .arg(&script)
        .output()
        .expect("failed to invoke bash");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    // Always print so failures show what the bash runner saw.
    println!("--- test_vendor_modules.sh stdout ---\n{stdout}");
    if !stderr.is_empty() {
        println!("--- test_vendor_modules.sh stderr ---\n{stderr}");
    }

    assert!(
        output.status.success(),
        "test_vendor_modules.sh failed with status {:?}",
        output.status,
    );
}
