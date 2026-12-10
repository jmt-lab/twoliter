//! Runs `scripts/tests/test_flag_mapping.sh` under `cargo test`.
//!
//! The bash suite checks the argv that the scripts extracted from
//! `build.Dockerfile` pass to `rpm2img`, `rpm2eif`, `img2img`, `eif2eif`,
//! `rpm2kit`, and `rpmbuild` for representative environments.

use std::path::PathBuf;
use std::process::Command;

#[test]
fn flag_mapping_bash_tests() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let script = manifest_dir.join("scripts/tests/test_flag_mapping.sh");

    assert!(
        script.is_file(),
        "test_flag_mapping.sh not found at {}",
        script.display(),
    );

    let output = Command::new("bash")
        .arg(&script)
        .output()
        .expect("failed to invoke bash");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    // Always print so failures show what the bash runner saw.
    println!("--- test_flag_mapping.sh stdout ---\n{stdout}");
    if !stderr.is_empty() {
        println!("--- test_flag_mapping.sh stderr ---\n{stderr}");
    }

    assert!(
        output.status.success(),
        "test_flag_mapping.sh failed with status {:?}",
        output.status,
    );
}
