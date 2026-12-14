//! `pint debug` against the v3 fixture, and the schema-version errors, through the binary.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const PINT: &str = env!("CARGO_BIN_EXE_pint");

fn fixture() -> PathBuf {
    std::path::absolute(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/projects/v3-local-kit"),
    )
    .unwrap()
}

fn pint(project: &Path, args: &[&str]) -> Output {
    Command::new(PINT)
        .arg("--project")
        .arg(project)
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn debug_model_matches_golden() {
    let root = fixture();
    let out = pint(&root, &["debug", "model"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let actual = String::from_utf8(out.stdout)
        .unwrap()
        .replace(&root.display().to_string(), "$ROOT");
    let golden = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/v3-local-kit.model.json");
    assert_eq!(actual, std::fs::read_to_string(golden).unwrap());
}

#[test]
fn debug_schema_prints_toml_and_json() {
    let root = fixture();
    let out = pint(&root, &["debug", "schema"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let toml = String::from_utf8(out.stdout).unwrap();
    assert!(
        toml.contains("[transform.\"//kits/bottlerocket/extra-3-kit\"]"),
        "{toml}"
    );

    let out = pint(&root, &["debug", "schema", "--format", "json"]);
    assert!(out.status.success());
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["transform"]["//packages/pkg-g"]["kind"], "rpm");
}

fn version_error(version: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("Twoliter.toml"),
        format!("schema-version = {version}\n"),
    )
    .unwrap();
    let out = pint(dir.path(), &["debug", "model"]);
    assert!(!out.status.success());
    String::from_utf8(out.stderr).unwrap()
}

#[test]
fn schema_version_errors() {
    let msg = version_error("\"3\"");
    assert!(msg.contains("schema-version must be an integer"), "{msg}");
    // Legacy projects load through twoliter's own parser.
    let msg = version_error("2");
    assert!(msg.contains("missing field `release-version`"), "{msg}");
}

#[test]
fn unknown_build_target_is_reported() {
    let out = pint(&fixture(), &["build", "package", "ghost"]);
    assert!(!out.status.success());
    let msg = String::from_utf8(out.stderr).unwrap();
    assert!(msg.contains("no package named `ghost`"), "{msg}");
}
