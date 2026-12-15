//! Differential builds (docs/pint/11 §3): each test project is built by twoliter and by
//! `pint build --legacy-layout`, and `pint-diff` compares the outputs. x86_64 only for now.
//!
//! Run with `cargo test -p integration-tests -- --ignored pint_diff`. Variants with Secure Boot
//! need a signing profile, which `PINT_DIFF_SBKEYS_PROFILE` names: a directory written by
//! `sbkeys/generate-local-sbkeys`, shared by both builds.

use crate::twoliter_build::copy_project_to_temp_dir;
use crate::twoliter_update::{LocalKit, TWOLITER_OVERRIDE};
use crate::{test_projects_dir, KitRegistry, TWOLITER_PATH};
use pint_diff::run::{build_and_diff, Kind, Target, Tools};
use std::path::Path;

const PINT_PATH: &str = env!("CARGO_BIN_FILE_PINT");
const ARCH: &str = "x86_64";

fn target(kind: Kind, name: &str) -> Target {
    Target {
        kind,
        name: name.to_string(),
    }
}

fn assert_same(repo: &Path, tools: &Tools, targets: &[Target]) {
    let work = tempfile::tempdir().unwrap();
    let report = build_and_diff(repo, work.path(), tools, targets).unwrap();
    for line in &report.compared {
        println!("same: {line}");
    }
    for line in &report.skipped {
        println!("skipped: {line}");
    }
    assert!(
        report.differences.is_empty(),
        "twoliter and pint builds differ:\n{}",
        report.differences.join("\n")
    );
    assert!(!report.compared.is_empty(), "nothing was compared");
}

fn tools(env: Vec<(String, String)>) -> Tools {
    Tools {
        twoliter: TWOLITER_PATH.into(),
        pint: PINT_PATH.into(),
        arch: ARCH.into(),
        env,
        sbkeys_profile: std::env::var_os("PINT_DIFF_SBKEYS_PROFILE").map(Into::into),
    }
}

#[test]
#[ignore]
fn pint_diff_local_kit() {
    let repo = copy_project_to_temp_dir(test_projects_dir().join("local-kit"));
    assert_same(
        repo.path(),
        &tools(Vec::new()),
        &[
            target(Kind::Kit, "extra-3-kit"),
            target(Kind::Variant, "hello-ootb"),
        ],
    );
}

#[test]
#[ignore]
fn pint_diff_external_kit() {
    // Publish local-kit's core-kit to a local registry and point external-kit at it, as
    // `twoliter_update` does.
    let registry = KitRegistry::new();
    LocalKit::build(&registry);
    let repo = copy_project_to_temp_dir(test_projects_dir().join("external-kit"));
    std::fs::write(
        repo.path().join("Twoliter.override"),
        TWOLITER_OVERRIDE.replace("__PORT__", &registry.port().to_string()),
    )
    .unwrap();
    let cert = registry.cert_file().display().to_string();
    assert_same(
        repo.path(),
        &tools(vec![
            ("TWOLITER_KIT_IMAGE_TOOL".into(), "crane".into()),
            ("SSL_CERT_FILE".into(), cert),
        ]),
        &[target(Kind::Kit, "extra-1-kit")],
    );
}

#[test]
#[ignore]
fn pint_diff_guest_images_kit() {
    let repo = copy_project_to_temp_dir(test_projects_dir().join("guest-images-kit"));
    assert_same(
        repo.path(),
        &tools(Vec::new()),
        &[
            target(Kind::Variant, "inner-variant"),
            target(Kind::Variant, "wrapper-variant"),
        ],
    );
}

#[test]
#[ignore]
fn pint_diff_local_kit_repack() {
    let repo = copy_project_to_temp_dir(test_projects_dir().join("local-kit"));
    assert_same(
        repo.path(),
        &tools(Vec::new()),
        &[target(Kind::Repack, "hello-ootb")],
    );
}
