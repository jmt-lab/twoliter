//! argv0 dispatch through a symlink, and `pint tool` parity with it.

use std::path::Path;
use std::process::{Command, Output};

const PINT: &str = env!("CARGO_BIN_EXE_pint");

fn run(program: &Path, args: &[&str]) -> Output {
    Command::new(program).args(args).output().unwrap()
}

#[test]
fn symlinked_tool_runs_the_tool() {
    let dir = tempfile::tempdir().unwrap();
    for tool in ["ukisys", "eif-builder", "pcrsys"] {
        let link = dir.path().join(tool);
        std::os::unix::fs::symlink(PINT, &link).unwrap();
        let via_link = run(&link, &["--help"]);
        assert!(via_link.status.success(), "{tool} --help failed");
        let help = String::from_utf8(via_link.stdout.clone()).unwrap();
        assert!(help.contains(&format!("Usage: {tool}")), "{help}");

        let via_tool = run(Path::new(PINT), &["tool", tool, "--help"]);
        assert_eq!(via_tool.status.code(), via_link.status.code());
        assert_eq!(via_tool.stdout, via_link.stdout, "{tool} help differs");
    }
}

#[test]
fn pint_runs_its_own_cli() {
    let out = run(Path::new(PINT), &["--help"]);
    assert!(out.status.success());
    let help = String::from_utf8(out.stdout).unwrap();
    assert!(help.contains("Usage: pint"), "{help}");
}

#[test]
fn unknown_tool_fails() {
    let out = run(Path::new(PINT), &["tool", "pubsys"]);
    assert_eq!(out.status.code(), Some(2));
}
