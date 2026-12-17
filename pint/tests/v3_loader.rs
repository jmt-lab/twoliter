//! The schema-version 3 loader against `tests/projects/v3-local-kit`, plus error cases.
//!
//! Golden files live in `tests/golden/`; regenerate them with `PINT_BLESS=1 cargo test -p pint`.

mod common;

use common::{golden, normalized};
use pint::load::{LoadOptions, load};
use pint::model::ValidateOptions;
use std::path::{Path, PathBuf};

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/projects/v3-local-kit")
}

#[test]
fn fixture_model_matches_golden() {
    let project = load(&fixture(), &LoadOptions::default()).unwrap();
    let model = &project.model;
    model
        .validate(ValidateOptions {
            require_lock: false,
        })
        .unwrap();
    // The override file redirects the vendor.
    assert_eq!(
        model.registry("bottlerocket"),
        Some("public.ecr.aws/bottlerocket")
    );
    golden("v3-local-kit.model.json", &normalized(model, &model.root));
}

#[test]
fn fixture_lowering_matches_golden() {
    let project = load(&fixture(), &LoadOptions::default()).unwrap();
    let schema = pint::lower::to_edo(&project.model).unwrap();
    golden(
        "v3-local-kit.schema.json",
        &normalized(&schema, &project.model.root),
    );
}

#[test]
fn cli_overrides_apply_after_the_override_file() {
    let options = LoadOptions {
        overrides: Vec::new(),
        vendors: vec![("bottlerocket".into(), "example.com/mirror".into())],
        read_only: false,
    };
    let project = load(&fixture(), &options).unwrap();
    assert_eq!(
        project.model.registry("bottlerocket"),
        Some("example.com/mirror")
    );
}

/// Writes a minimal v3 project with the given extra files.
fn project(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let mut all = vec![(
        "Twoliter.toml",
        r#"schema-version = 3
release-version = "1.0.0"
project-vendor = "bottlerocket"

[sdk]
name = "bottlerocket-sdk"
vendor = "bottlerocket"
version = "0.66.0"

[vendor.bottlerocket]
registry = "public.ecr.aws/bottlerocket"
"#,
    )];
    all.extend_from_slice(files);
    for (path, body) in all {
        let path = dir.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }
    dir
}

fn load_err(dir: &tempfile::TempDir) -> String {
    load(dir.path(), &LoadOptions::default())
        .unwrap_err()
        .to_string()
}

const LEGACY_CARGO: &str = r#"[package]
name = "pkg"
version = "0.1.0"

[package.metadata.build-package]
source-groups = []
"#;

const PLAIN_CARGO: &str = r#"[package]
name = "pkg"
version = "0.1.0"
"#;

/// Mixed mode: a directory described only by Cargo metadata loads through the legacy loader.
#[test]
fn cargo_metadata_alone_loads_through_the_legacy_loader() {
    let dir = project(&[
        (
            "Cargo.toml",
            "[workspace]\nresolver = \"2\"\nmembers = [\"packages/pkg\"]\n",
        ),
        (
            "packages/pkg/Cargo.toml",
            &format!("{LEGACY_CARGO}\n[lib]\npath = \"lib.rs\"\n"),
        ),
        ("packages/pkg/lib.rs", ""),
        ("packages/pkg/pkg.spec", "Name: pkg\n"),
        (
            "packages/other/package.toml",
            "[package]\ndepends = [\"pkg\"]\n",
        ),
    ]);
    let project = load(dir.path(), &LoadOptions::default()).unwrap();
    let names: Vec<&String> = project.model.packages.keys().collect();
    assert_eq!(names, ["other", "pkg"]);
    let pkg = &project.model.packages["pkg"];
    assert_eq!(pkg.dir, Path::new("packages/pkg"));
    assert!(
        pkg.inputs
            .files
            .contains(&PathBuf::from("packages/pkg/Cargo.toml"))
    );
    project
        .model
        .validate(ValidateOptions {
            require_lock: false,
        })
        .unwrap();
}

#[test]
fn cargo_metadata_next_to_package_toml_is_an_error() {
    let dir = project(&[
        ("packages/pkg/Cargo.toml", LEGACY_CARGO),
        ("packages/pkg/package.toml", "[package]\n"),
    ]);
    let msg = load_err(&dir);
    assert!(msg.contains("remove the Cargo metadata"), "{msg}");
}

#[test]
fn plain_cargo_toml_next_to_package_toml_is_allowed() {
    let dir = project(&[
        ("packages/pkg/Cargo.toml", PLAIN_CARGO),
        ("packages/pkg/package.toml", "[package]\n"),
        ("packages/other/Cargo.toml", PLAIN_CARGO),
    ]);
    let project = load(dir.path(), &LoadOptions::default()).unwrap();
    let names: Vec<&String> = project.model.packages.keys().collect();
    assert_eq!(names, ["pkg"]);
}

#[test]
fn source_alias_equals_native_form() {
    let sha = "f".repeat(128);
    let alias = format!(
        "[package]\n[[package.source]]\nurl = \"https://example.com/a.tar.gz\"\nref = \"sha512:{sha}\"\nout = \"a.tar.gz\"\n"
    );
    let native = format!(
        "[package]\n[[package.external-files]]\nurl = \"https://example.com/a.tar.gz\"\nsha512 = \"{sha}\"\npath = \"a.tar.gz\"\n"
    );
    let a = project(&[("packages/pkg/package.toml", &alias)]);
    let b = project(&[("packages/pkg/package.toml", &native)]);
    let a = load(a.path(), &LoadOptions::default()).unwrap().model;
    let b = load(b.path(), &LoadOptions::default()).unwrap().model;
    assert_eq!(a.packages["pkg"], b.packages["pkg"]);
    assert_eq!(a.packages["pkg"].external_files[0].sha512, sha);

    let bad = project(&[(
        "packages/pkg/package.toml",
        "[package]\n[[package.source]]\nurl = \"u\"\nref = \"sha256:00\"\n",
    )]);
    assert!(load_err(&bad).contains("must have the form `sha512:<hex>`"));
}

#[test]
fn unknown_keys_are_rejected() {
    let dir = project(&[("packages/pkg/package.toml", "[package]\nbogus = 1\n")]);
    assert!(load_err(&dir).contains("unknown field `bogus`"));
}

#[test]
fn edo_toml_overlays_are_collected() {
    let dir = project(&[
        (
            "edo.toml",
            "schema-version = \"1\"\n[config.container]\npids_limit = 5\n",
        ),
        ("packages/pkg/package.toml", "[package]\n"),
        (
            "packages/pkg/edo.toml",
            "schema-version = \"1\"\n[source.extra]\nkind = \"local\"\npath = \".\"\n",
        ),
    ]);
    let project = load(dir.path(), &LoadOptions::default()).unwrap();
    let overlay = serde_json::to_value(&project.overlay).unwrap();
    assert_eq!(overlay["config"]["container"]["pids_limit"], 5);
    let sources: Vec<String> = overlay["source"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    assert_eq!(sources, ["//packages/extra"]);
}

#[test]
fn edo_lock_is_read() {
    let dir = project(&[(
        "edo.lock.json",
        r#"{"digest": "d", "refs": {"//bottlerocket-sdk": {"kind": "image", "environment": null, "source": null, "ref": "sha256:11", "uri": "public.ecr.aws/bottlerocket/bottlerocket-sdk:v0.66.0"}}}"#,
    )]);
    let model = load(dir.path(), &LoadOptions::default()).unwrap().model;
    let lock = model.lock.as_ref().unwrap();
    assert_eq!(lock.images["//bottlerocket-sdk"].digest, "sha256:11");
    model.validate(ValidateOptions::default()).unwrap();
}
