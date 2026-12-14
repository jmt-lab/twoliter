//! `pint update` on a legacy project writes the `Twoliter.lock` that `twoliter update` writes.
//!
//! [`pint_update_matches_twoliter_update`] needs the network and a twoliter binary:
//! `TWOLITER=<path> cargo test -p pint -- --ignored`.

mod common;

use std::path::Path;
use std::process::Command;

fn run(cmd: &mut Command) {
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "{cmd:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn lock(root: &Path) -> String {
    std::fs::read_to_string(root.join("Twoliter.lock")).unwrap()
}

#[test]
#[ignore]
fn pint_update_matches_twoliter_update() {
    let twoliter = std::env::var("TWOLITER").expect("set TWOLITER to a twoliter binary");
    // `local-kit` resolves its SDK from public.ecr.aws through `Twoliter.override`.
    for project in ["local-kit"] {
        let (_a, by_twoliter) = common::project_copy(project);
        let (_b, by_pint) = common::project_copy(project);
        for root in [&by_twoliter, &by_pint] {
            std::fs::remove_file(root.join("Twoliter.lock")).ok();
        }
        run(Command::new(&twoliter)
            .arg("update")
            .arg("--project-path")
            .arg(by_twoliter.join("Twoliter.toml")));
        run(Command::new(env!("CARGO_BIN_EXE_pint"))
            .arg("--project")
            .arg(&by_pint)
            .arg("update"));
        assert_eq!(lock(&by_pint), lock(&by_twoliter), "{project}");
    }
}

/// twoliter's lock code would not see pint's redirects, so they are refused.
#[test]
fn pint_update_refuses_cli_redirects() {
    let (_dir, root) = common::project_copy("local-kit");
    let before = lock(&root);
    for redirect in [
        ["--vendor", "bottlerocket=mirror.example"],
        ["--override", "o.toml"],
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_pint"))
            .arg("--project")
            .arg(&root)
            .args(redirect)
            .arg("update")
            .output()
            .unwrap();
        assert!(!out.status.success(), "{redirect:?}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("Twoliter.override"), "{stderr}");
    }
    assert_eq!(lock(&root), before);
}
