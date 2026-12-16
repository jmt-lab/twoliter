//! pint: the Bottlerocket build tool built on edo (docs/pint).
//!
//! * [`cli`]: the `pint` command line
//! * [`model`]: `ProjectModel`, the format-independent project description
//! * [`lower`]: lowering the model to an edo schema
//! * [`tools`]: the multicall tool table and container staging

pub mod check;
pub mod cli;
pub mod error;
#[doc(hidden)]
pub mod fingerprint;
pub mod load;
pub mod lower;
pub mod migrate;
pub mod model;
pub mod publish;
pub mod secrets;
pub mod source;
#[cfg(test)]
pub(crate) mod test_util;
pub mod tools;
pub mod transform;

pub use error::{Error, Result};

use edo::context::{Context, FromElement};
use edo::source::{Source, Vendor};
use edo::transform::Transform;
use std::sync::Arc;

/// Registers pint's transforms, sources, and vendors with `ctx`, next to edo-core's.
pub fn register(ctx: &Context) {
    edo_core::register_core(ctx);
    let registry = ctx.registry();
    registry.register_transform(
        "rpm",
        Arc::new(async |element, ctx| {
            Ok(Transform::new(
                transform::rpm::RpmTransform::new(&element, &ctx).await?,
            ))
        }),
    );
    registry.register_transform(
        "bundle-modules",
        Arc::new(async |element, ctx| {
            Ok(Transform::new(
                transform::bundle::BundleTransform::new(&element, &ctx).await?,
            ))
        }),
    );
    registry.register_transform(
        "kit",
        Arc::new(async |element, ctx| {
            Ok(Transform::new(
                transform::kit::KitTransform::new(&element, &ctx).await?,
            ))
        }),
    );
    registry.register_transform(
        "variant-repo",
        Arc::new(async |element, ctx| {
            Ok(Transform::new(
                transform::variant::repo::RepoTransform::new(&element, &ctx).await?,
            ))
        }),
    );
    registry.register_transform(
        "variant-image",
        Arc::new(async |element, ctx| {
            Ok(Transform::new(
                transform::variant::image::ImageTransform::new(&element, &ctx).await?,
            ))
        }),
    );
    registry.register_transform(
        "variant-migrations",
        Arc::new(async |element, ctx| {
            Ok(Transform::new(
                transform::variant::migrations::MigrationsTransform::new(&element, &ctx).await?,
            ))
        }),
    );
    registry.register_transform(
        "variant-kmodkit",
        Arc::new(async |element, ctx| {
            Ok(Transform::new(
                transform::variant::kmodkit::KmodkitTransform::new(&element, &ctx).await?,
            ))
        }),
    );
    registry.register_transform(
        "variant-repack",
        Arc::new(async |element, ctx| {
            Ok(Transform::new(
                transform::variant::repack::RepackTransform::new(&element, &ctx).await?,
            ))
        }),
    );
    registry.register_transform(
        "sdk-task",
        Arc::new(async |element, ctx| {
            Ok(Transform::new(
                transform::sdk_task::SdkTaskTransform::new(&element, &ctx).await?,
            ))
        }),
    );
    registry.register_source(
        "kit-image",
        Arc::new(async |element, ctx| {
            Ok(Source::new(
                source::KitImageSource::new(&element, &ctx).await?,
            ))
        }),
    );
    registry.register_vendor(
        "kit-image",
        Arc::new(async |element, ctx| {
            Ok(Vendor::new(
                source::KitImageVendor::new(&element, &ctx).await?,
            ))
        }),
    );
    registry.register_source(
        "twoliter-image",
        Arc::new(async |element, ctx| {
            Ok(Source::new(
                source::TwoliterImageSource::new(&element, &ctx).await?,
            ))
        }),
    );
    registry.register_vendor(
        "image-alias",
        Arc::new(async |element, ctx| {
            Ok(Vendor::new(
                source::ImageAliasVendor::new(&element, &ctx).await?,
            ))
        }),
    );
    registry.register_source(
        "lookaside",
        Arc::new(async |element, ctx| {
            Ok(Source::new(
                source::LookasideSource::new(&element, &ctx).await?,
            ))
        }),
    );
}

include!(concat!(env!("OUT_DIR"), "/tools_fingerprint.rs"));

#[cfg(test)]
mod test {
    use super::*;
    use crate::test_util::copy_dir;
    use std::path::{Path, PathBuf};

    fn workspace() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .to_path_buf()
    }

    fn compute(root: &Path) -> String {
        compute_with(root, &workspace().join("Cargo.toml"))
    }

    fn compute_with(root: &Path, cargo_toml: &Path) -> String {
        fingerprint::compute(
            &root.join("tools"),
            &workspace().join("Cargo.lock"),
            cargo_toml,
            build_scripts::FINGERPRINT,
            fingerprint::TOOL_CRATES,
        )
        .unwrap()
        .digest
    }

    #[test]
    fn fingerprint_is_stable() {
        assert_eq!(TOOLS_FINGERPRINT.len(), 64);
        assert_eq!(compute(&workspace()), TOOLS_FINGERPRINT);
        assert_eq!(compute(&workspace()), compute(&workspace()));
    }

    #[test]
    fn fingerprint_tracks_tool_sources_only() {
        let tmp = tempfile::tempdir().unwrap();
        copy_dir(&workspace().join("tools"), &tmp.path().join("tools"));
        let base = compute(tmp.path());
        assert_eq!(base, TOOLS_FINGERPRINT);

        let pubsys = tmp.path().join("tools/pubsys/src/main.rs");
        std::fs::write(&pubsys, "// unrelated change\n").unwrap();
        assert_eq!(compute(tmp.path()), base, "pubsys is not a container tool");

        let ukisys = tmp.path().join("tools/ukisys/src/lib.rs");
        let mut body = std::fs::read_to_string(&ukisys).unwrap();
        body.push_str("\n// change\n");
        std::fs::write(&ukisys, body).unwrap();
        assert_ne!(compute(tmp.path()), base, "ukisys runs in the container");
    }

    #[test]
    fn fingerprint_tracks_workspace_manifest() {
        let tmp = tempfile::tempdir().unwrap();
        let manifest = tmp.path().join("Cargo.toml");
        let original = std::fs::read_to_string(workspace().join("Cargo.toml")).unwrap();
        std::fs::write(&manifest, format!("{original}\n# comment\n")).unwrap();
        assert_eq!(
            compute_with(&workspace(), &manifest),
            TOOLS_FINGERPRINT,
            "only the sections tools build with count"
        );
        std::fs::write(
            &manifest,
            format!("{original}\n[profile.custom]\ninherits = \"release\"\n"),
        )
        .unwrap();
        assert_ne!(compute_with(&workspace(), &manifest), TOOLS_FINGERPRINT);
    }

    #[test]
    fn fingerprint_tracks_build_scripts() {
        let a = fingerprint::compute(
            &workspace().join("tools"),
            &workspace().join("Cargo.lock"),
            &workspace().join("Cargo.toml"),
            "0000",
            fingerprint::TOOL_CRATES,
        )
        .unwrap();
        assert_ne!(a.digest, TOOLS_FINGERPRINT);
    }
}
