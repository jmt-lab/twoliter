//! The variant transforms: `variant-repo` downloads the RPMs an image installs, and
//! `variant-image` builds the images from them.

pub mod image;
pub mod repo;

use crate::lower::wire::VariantConfig;
use buildsys::manifest::{ImageFeature, ImageFormat, PartitionPlan, resolved_image_layout};
use std::collections::BTreeMap;

/// Every image feature as the env variable the scripts read: set (to `1`, or `yes` for
/// `standalone-image`) when enabled, unset otherwise. Matches buildsys's build args.
fn feature_vars(cfg: &VariantConfig) -> BTreeMap<String, String> {
    cfg.variant
        .manifest
        .resolved_image_features()
        .into_iter()
        .map(|feature| {
            let value = if feature == ImageFeature::StandaloneImage {
                "yes"
            } else {
                "1"
            };
            (feature.to_string(), value.to_string())
        })
        .collect()
}

/// What the variant's images are signed with.
pub(crate) fn image_signing(cfg: &VariantConfig) -> crate::secrets::ImageSigning {
    let manifest = &cfg.variant.manifest;
    let uki = manifest.image_format == Some(ImageFormat::Uki);
    crate::secrets::ImageSigning {
        require_sbkeys: uki
            || manifest
                .resolved_image_features()
                .contains(&ImageFeature::UefiSecureBoot),
        uki,
        // `rpm2eif` signs the EIF, and `img2img` re-signs the EIFs of guest images.
        eif: manifest.image_format == Some(ImageFormat::Eif)
            || manifest
                .guest_images
                .as_ref()
                .is_some_and(|g| !g.is_empty()),
    }
}

/// The signing config in the element's config, which lowering resolves, else the defaults.
pub(crate) fn signing_config(
    element: &edo::context::Element,
    root: &std::path::Path,
    args: &std::collections::HashMap<String, String>,
) -> crate::transform::Result<crate::secrets::SigningConfig> {
    match element.config.get(crate::secrets::SIGNING) {
        Some(value) => serde_json::from_value(value.clone()).map_err(|source| {
            crate::transform::Error::Serialize {
                addr: element.addr.clone(),
                source,
            }
        }),
        None => Ok(crate::secrets::SigningConfig::resolve(root, args)),
    }
}

fn image_format(cfg: &VariantConfig) -> &'static str {
    match cfg.variant.manifest.image_format {
        Some(ImageFormat::Eif) => "eif",
        Some(ImageFormat::Raw) | None => "raw",
        Some(ImageFormat::Qcow2) => "qcow2",
        Some(ImageFormat::Uki) => "uki",
        Some(ImageFormat::Vmdk) => "vmdk",
    }
}

/// The variant's identity, image features, and image layout, as buildsys passes them to the
/// `rpm-macros-and-bconds`, `repobuild`, and `imgbuild` stages.
pub(crate) fn variant_vars(
    cfg: &VariantConfig,
) -> Result<BTreeMap<String, String>, bottlerocket_variant::error::Error> {
    let manifest = &cfg.variant.manifest;
    let parsed = bottlerocket_variant::Variant::new(&cfg.variant.name)?
        .with_overrides(&cfg.variant.attribute_overrides())?;
    let features = manifest.resolved_image_features();
    let layout = resolved_image_layout(
        &manifest.image_layout,
        &features,
        manifest.image_format.as_ref(),
    );
    let (os_publish, data_publish) = layout.publish_image_sizes_gib();
    let mut vars = BTreeMap::from([
        ("VARIANT".to_string(), cfg.variant.name.clone()),
        ("VARIANT_PLATFORM".into(), parsed.platform().to_string()),
        ("VARIANT_RUNTIME".into(), parsed.runtime().to_string()),
        ("VARIANT_FAMILY".into(), parsed.family().to_string()),
        (
            "VARIANT_FLAVOR".into(),
            parsed.variant_flavor().unwrap_or_default().to_string(),
        ),
        ("IMAGE_FORMAT".into(), image_format(cfg).to_string()),
        (
            "OS_IMAGE_SIZE_GIB".into(),
            layout.os_image_size_gib().to_string(),
        ),
        (
            "DATA_IMAGE_SIZE_GIB".into(),
            layout.data_image_size_gib.to_string(),
        ),
        ("OS_IMAGE_PUBLISH_SIZE_GIB".into(), os_publish.to_string()),
        (
            "DATA_IMAGE_PUBLISH_SIZE_GIB".into(),
            data_publish.to_string(),
        ),
        (
            "PARTITION_PLAN".into(),
            match layout.partition_plan {
                PartitionPlan::Split => "split",
                PartitionPlan::Unified => "unified",
            }
            .to_string(),
        ),
        (
            "KERNEL_PARAMETERS".into(),
            manifest
                .kernel_parameters
                .clone()
                .unwrap_or_default()
                .join(" "),
        ),
        (
            "EIF_PCIE_FLAGS".into(),
            manifest
                .eif_pcie_flags
                .map(|v| format!("{v:x}"))
                .unwrap_or_default(),
        ),
        (
            "EIF_KERNEL_FORMAT".into(),
            manifest
                .eif_kernel_format
                .map(|f| f.as_str().to_string())
                .unwrap_or_default(),
        ),
        ("PROJECT_VENDOR".into(), cfg.project.project_vendor.clone()),
        ("VERSION_ID".into(), cfg.project.release_version.clone()),
    ]);
    vars.extend(feature_vars(cfg));
    Ok(vars)
}

/// Fails unless the variant's `supported-arches`, when set, include `arch`. buildsys skips
/// such variants; `pint build variant` does too, and building one any other way is an error.
pub(crate) fn check_arch(
    addr: &edo::context::Addr,
    cfg: &VariantConfig,
    arch: buildsys::manifest::SupportedArch,
) -> crate::transform::Result<()> {
    match &cfg.variant.manifest.supported_arches {
        Some(arches) if !arches.contains(&arch) => crate::transform::InvalidSnafu {
            addr: addr.clone(),
            message: format!("{arch} is not one of the variant's supported-arches"),
        }
        .fail(),
        _ => Ok(()),
    }
}
