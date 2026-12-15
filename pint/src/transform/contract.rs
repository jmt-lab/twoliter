//! Script contract tests (docs/pint/11, §4): each transform provides every env variable and
//! flag that the header of each script it runs documents as an input.

use super::{bundle, kit, rpm, variant};
use build_scripts::{RPM_LOCAL_REPO, Script};
use buildsys::manifest::{ImageFeature, SupportedArch};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// The inputs a script's header documents.
#[derive(Debug, Default)]
struct Contract {
    env: BTreeSet<String>,
    flags: BTreeSet<String>,
}

fn is_var(token: &str) -> bool {
    token.len() > 1
        && token.starts_with(|c: char| c.is_ascii_uppercase())
        && token
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

/// Parses the `Inputs:` section of a script header: `--flag=` options, and `env A, B` lines
/// with their indented continuations.
fn contract(script: &Script) -> Contract {
    let mut contract = Contract::default();
    let mut in_inputs = false;
    let mut in_env = false;
    for line in script.body.lines() {
        let Some(text) = line.strip_prefix('#') else {
            if in_inputs {
                break;
            }
            continue;
        };
        let trimmed = text.trim();
        if trimmed == "Inputs:" {
            in_inputs = true;
            continue;
        }
        if !in_inputs {
            continue;
        }
        if trimmed.ends_with(':') && !text.starts_with("   ") {
            break;
        }
        for word in trimmed.split_whitespace() {
            if let Some(flag) = word.strip_prefix("--")
                && let Some((name, _)) = flag.split_once('=')
            {
                contract.flags.insert(name.to_string());
            }
        }
        let rest = if let Some(rest) = trimmed.strip_prefix("env ") {
            in_env = true;
            rest
        } else if in_env && text.starts_with("     ") {
            trimmed
        } else {
            in_env = false;
            continue;
        };
        for token in rest.split([',', ' ']).filter(|t| !t.is_empty()) {
            if is_var(token) {
                contract.env.insert(token.to_string());
            } else {
                break;
            }
        }
    }
    contract
}

/// Variables a transform may leave unset: image features are set only when enabled, and
/// `RPMBUILD_WRAPPER` is twoliter's `unplug`, which edo's isolated environment replaces.
fn optional() -> BTreeSet<String> {
    let mut optional: BTreeSet<String> = [
        ImageFeature::GrubSetPrivateVar,
        ImageFeature::SystemdNetworkd,
        ImageFeature::XfsDataPartition,
        ImageFeature::ErofsRootPartition,
        ImageFeature::UefiSecureBoot,
        ImageFeature::Fips,
        ImageFeature::InPlaceUpdates,
        ImageFeature::HostContainers,
        ImageFeature::ExternalKmodDevelopment,
        ImageFeature::EncryptedStorage,
        ImageFeature::EphemeralEncryptionKeys,
        ImageFeature::StandaloneImage,
        ImageFeature::NvidiaDualBranch,
    ]
    .iter()
    .map(|f| f.to_string())
    .collect();
    optional.insert("RPMBUILD_WRAPPER".into());
    optional
}

/// Scripts that `script` sources, whose inputs it inherits.
fn sourced(script: &Script) -> Vec<Script> {
    let marker = format!("${{0%/*}}/{}", RPM_LOCAL_REPO.name);
    if script.body.contains(&marker) {
        vec![RPM_LOCAL_REPO]
    } else {
        Vec::new()
    }
}

fn check(what: &str, vars: &BTreeMap<String, String>, steps: &[super::Step], staged: &[Script]) {
    let optional = optional();
    for step in steps {
        let (script, args) = (&step.script, &step.args);
        assert!(
            staged.iter().any(|s| s.name == script.name),
            "{what} runs {} without staging it",
            script.name
        );
        let passed: BTreeSet<String> = args
            .iter()
            .filter_map(|a| {
                a.strip_prefix("--")?
                    .split_once('=')
                    .map(|(n, _)| n.to_string())
            })
            .collect();
        let mut documented = contract(script);
        assert!(
            !documented.env.is_empty() || !documented.flags.is_empty(),
            "{} has no documented inputs",
            script.name
        );
        for inner in sourced(script) {
            assert!(staged.iter().any(|s| s.name == inner.name));
            documented.env.extend(contract(&inner).env);
        }
        let missing_flags: Vec<_> = documented.flags.difference(&passed).collect();
        assert!(
            missing_flags.is_empty(),
            "{what} does not pass {missing_flags:?} to {}",
            script.name
        );
        let missing_env: Vec<_> = documented
            .env
            .iter()
            .filter(|v| !vars.contains_key(*v) && !optional.contains(*v))
            .collect();
        assert!(
            missing_env.is_empty(),
            "{what} does not set {missing_env:?} for {}",
            script.name
        );
    }
}

/// The element configs the fixture project lowers to, by kind. One package bundles the Go
/// modules of an external file, which the fixture has none of.
fn configs(kind: &str) -> Vec<serde_json::Value> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/projects/v3-local-kit");
    let mut project = crate::load::load(&root, &Default::default()).unwrap();
    let pkg = project.model.packages.values_mut().next().unwrap();
    pkg.external_files.push(buildsys::manifest::ExternalFile {
        path: None,
        sha512: "a".repeat(128),
        url: "https://example.com/module-1.0.tar.gz".into(),
        force_upstream: None,
        bundle_modules: Some(vec![
            buildsys::manifest::BundleModule::Go,
            buildsys::manifest::BundleModule::Rust,
        ]),
        bundle_root_path: None,
        bundle_output_path: None,
    });
    let schema = crate::lower::to_edo(&project.model).unwrap();
    let configs: Vec<serde_json::Value> = schema
        .transforms()
        .values()
        .filter(|e| e.kind == kind)
        .map(|e| serde_json::to_value(&e.config).unwrap())
        .collect();
    assert!(!configs.is_empty(), "the fixture has no {kind} elements");
    configs
}

const HOME: &str = "/root";
const ARCH: SupportedArch = SupportedArch::X86_64;

fn build_id() -> (String, String) {
    ("0123abcd".into(), "1700000000".into())
}

#[test]
fn parses_headers() {
    let c = contract(&build_scripts::RPMBUILD_BUILDDEP);
    assert!(c.flags.contains("rpms-dir") && c.flags.contains("sources-dir"));
    assert!(c.env.contains("EXTERNAL_KIT_DEPENDENCIES"), "{c:?}");
    let c = contract(&build_scripts::RPMBUILD_PACKAGE);
    assert!(c.env.contains("BUILD_ID_TIMESTAMP") && c.env.contains("RPMBUILD_WRAPPER"));
    assert!(!c.env.contains("Unix"));
}

#[test]
fn rpm_transform_covers_its_scripts() {
    for cfg in configs("rpm") {
        let cfg = serde_json::from_value(cfg).unwrap();
        check(
            "rpm",
            &rpm::vars(&cfg, ARCH, &build_id()),
            &rpm::steps(&cfg, Path::new(HOME)),
            rpm::SCRIPTS,
        );
    }
}

#[test]
fn kit_transform_covers_its_scripts() {
    for cfg in configs("kit") {
        let cfg = serde_json::from_value(cfg).unwrap();
        check(
            "kit",
            &kit::vars(&cfg, ARCH, &build_id(), Path::new(HOME)),
            &kit::steps(Path::new(HOME)),
            kit::SCRIPTS,
        );
    }
}

#[test]
fn variant_transforms_cover_their_scripts() {
    for cfg in configs("variant-repo") {
        let cfg = serde_json::from_value(cfg).unwrap();
        check(
            "variant-repo",
            &variant::repo::vars(&cfg, ARCH, &build_id()).unwrap(),
            &variant::repo::steps(Path::new(HOME)),
            variant::repo::SCRIPTS,
        );
    }
    for cfg in configs("variant-image") {
        let cfg = serde_json::from_value(cfg).unwrap();
        check(
            "variant-image",
            &variant::image::vars(&cfg, ARCH, &build_id(), Path::new(HOME)).unwrap(),
            &variant::image::steps(Path::new(HOME)),
            variant::image::SCRIPTS,
        );
    }
}

#[test]
fn archive_transforms_cover_their_scripts() {
    for cfg in configs("variant-migrations") {
        let cfg = serde_json::from_value(cfg).unwrap();
        check(
            "variant-migrations",
            &variant::migrations::vars(&cfg, ARCH, &build_id()),
            &variant::migrations::steps(Path::new(HOME)),
            variant::migrations::SCRIPTS,
        );
    }
    for cfg in configs("variant-kmodkit") {
        let cfg = serde_json::from_value(cfg).unwrap();
        check(
            "variant-kmodkit",
            &variant::kmodkit::vars(&cfg, ARCH, &build_id()),
            &variant::kmodkit::steps(Path::new(HOME)),
            variant::kmodkit::SCRIPTS,
        );
    }
}

/// `Variant::rpm_macros` for the full variant writes what `rpm-macros-and-bconds` does.
#[test]
fn variant_macros_match_rpm_macros_and_bconds() {
    use buildsys::manifest::ImageFormat;
    let base: crate::lower::wire::VariantConfig =
        serde_json::from_value(configs("variant-repo").remove(0)).unwrap();
    type Sample<'a> = (&'a str, &'a [(ImageFeature, bool)], Option<ImageFormat>);
    let samples: [Sample; 4] = [
        ("aws-dev", &[], None),
        (
            "aws-k8s-1.31-nvidia",
            &[
                (ImageFeature::UefiSecureBoot, true),
                (ImageFeature::Fips, true),
                (ImageFeature::InPlaceUpdates, true),
                (ImageFeature::NvidiaDualBranch, true),
            ],
            None,
        ),
        (
            "metal-k8s-1.31",
            &[(ImageFeature::ExternalKmodDevelopment, true)],
            Some(ImageFormat::Uki),
        ),
        (
            "vmware-k8s-1.31",
            &[(ImageFeature::StandaloneImage, true)],
            Some(ImageFormat::Vmdk),
        ),
    ];
    for (name, features, format) in samples {
        let mut cfg = base.clone();
        cfg.variant.name = name.into();
        cfg.variant.manifest.image_features = Some(features.iter().copied().collect());
        cfg.variant.manifest.image_format = format;
        let vars = variant::repo::vars(&cfg, ARCH, &build_id()).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("rpm-macros-and-bconds");
        std::fs::write(&script, build_scripts::RPM_MACROS_AND_BCONDS.body).unwrap();
        let out = std::process::Command::new("bash")
            .arg(&script)
            .current_dir(dir.path())
            .env_clear()
            .envs(&vars)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let read = |f: &str| std::fs::read_to_string(dir.path().join(f)).unwrap();
        let (macros, bconds) = cfg.variant.rpm_macros(None).unwrap();
        assert_eq!(macros, read("generated.rpmmacros"), "{name}");
        assert_eq!(bconds, read("generated.bconds"), "{name}");
    }
}

#[test]
fn repack_transform_covers_its_scripts() {
    for cfg in configs("variant-repack") {
        let cfg = serde_json::from_value(cfg).unwrap();
        check(
            "variant-repack",
            // `RepackVariantBuildArgs` are the image build's.
            &variant::image::vars(&cfg, ARCH, &build_id(), Path::new(HOME)).unwrap(),
            &variant::repack::steps(&cfg, &build_id(), Path::new(HOME)),
            variant::repack::SCRIPTS,
        );
    }
}

#[test]
fn bundle_transform_covers_its_scripts() {
    for cfg in configs("bundle-modules") {
        let cfg: crate::lower::wire::BundleConfig = serde_json::from_value(cfg).unwrap();
        let steps = bundle::steps(&cfg);
        assert_eq!(steps.len(), 2, "one step per bundled module kind");
        check(
            "bundle-modules",
            &bundle::vars(Path::new(HOME)),
            &steps,
            bundle::SCRIPTS,
        );
    }
}
