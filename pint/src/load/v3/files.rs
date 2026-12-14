//! The on-disk formats of a schema-version 3 project.

use crate::model::{CacheSpec, ImageRef, Layout, Lookaside, Vendor};
use buildsys::manifest::{
    BuildVariant, BundleModule, ExternalFile, ImageFeature, VariantSensitivity,
};
use semver::Version;
use serde::de::IgnoredAny;
use serde::{Deserialize, Deserializer};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

/// `Twoliter.toml`.
#[derive(Deserialize, Debug, Clone)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct TwoliterToml {
    #[allow(dead_code)]
    pub schema_version: u32,
    pub release_version: Version,
    pub project_vendor: String,
    pub sdk: ImageRef,
    #[serde(default)]
    pub vendor: BTreeMap<String, Vendor>,
    #[serde(default)]
    pub kit: Vec<ImageRef>,
    #[serde(default)]
    pub lookaside: Option<Lookaside>,
    #[serde(default)]
    pub storage: StorageToml,
    #[serde(default)]
    pub layout: Layout,
}

#[derive(Deserialize, Debug, Clone, Default)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct StorageToml {
    #[serde(default)]
    pub build_cache: Option<CacheSpec>,
    #[serde(default)]
    pub output_cache: Option<CacheSpec>,
}

/// `package.toml`.
#[derive(Deserialize, Debug, Clone)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct PackageToml {
    pub package: PackageTable,
}

#[derive(Deserialize, Debug, Clone)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct PackageTable {
    /// Defaults to the directory name.
    pub name: Option<String>,
    /// The legacy `build-package.package-name`; defaults to `name`.
    pub rpm_name: Option<String>,
    /// Defaults to `<rpm-name>.spec`.
    pub spec: Option<PathBuf>,
    #[serde(default)]
    pub depends: BTreeSet<String>,
    /// Local kits whose packages the build requires.
    #[serde(default)]
    pub kits: BTreeSet<String>,
    #[serde(default)]
    pub source_groups: Vec<PathBuf>,
    #[serde(default)]
    pub variant_sensitive: Option<VariantSensitivity>,
    #[serde(default)]
    pub package_features: Vec<ImageFeature>,
    #[serde(default)]
    pub module_signing: bool,
    #[serde(default)]
    pub releases_url: Option<String>,
    #[serde(default)]
    pub external_files: Vec<ExternalFile>,
    /// The PoC form of `external-files`.
    #[serde(default)]
    pub source: Vec<SourceAlias>,
}

/// `[[package.source]]`: `url`, `ref = "sha512:<hex>"`, an optional output name `out`, and the
/// `external-files` options `force-upstream`, `bundle-modules`, `bundle-root-path`, and
/// `bundle-output-path`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceAlias(pub ExternalFile);

impl<'de> Deserialize<'de> for SourceAlias {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "kebab-case", deny_unknown_fields)]
        struct Raw {
            url: String,
            #[serde(rename = "ref")]
            reference: String,
            #[serde(default)]
            out: Option<PathBuf>,
            #[serde(default)]
            force_upstream: Option<bool>,
            #[serde(default)]
            bundle_modules: Option<Vec<BundleModule>>,
            #[serde(default)]
            bundle_root_path: Option<PathBuf>,
            #[serde(default)]
            bundle_output_path: Option<PathBuf>,
        }
        let raw = Raw::deserialize(deserializer)?;
        let sha512 = raw.reference.strip_prefix("sha512:").ok_or_else(|| {
            serde::de::Error::custom(format!(
                "`ref = \"{}\"` must have the form `sha512:<hex>`",
                raw.reference
            ))
        })?;
        Ok(SourceAlias(ExternalFile {
            path: raw.out,
            sha512: sha512.to_string(),
            url: raw.url,
            force_upstream: raw.force_upstream,
            bundle_modules: raw.bundle_modules,
            bundle_root_path: raw.bundle_root_path,
            bundle_output_path: raw.bundle_output_path,
        }))
    }
}

/// `kit.toml`.
#[derive(Deserialize, Debug, Clone)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct KitToml {
    pub kit: KitTable,
}

#[derive(Deserialize, Debug, Clone)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct KitTable {
    /// Defaults to the directory name.
    pub name: Option<String>,
    /// Defaults to the project vendor.
    pub vendor: Option<String>,
    #[serde(default)]
    pub packages: BTreeSet<String>,
    /// Local kits this kit depends on.
    #[serde(default)]
    pub kits: BTreeSet<String>,
}

/// `variant.toml`.
#[derive(Deserialize, Debug, Clone)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct VariantToml {
    pub variant: VariantTable,
}

/// The `build-variant` manifest plus the v3 additions.
#[derive(Deserialize, Debug, Clone)]
#[serde(try_from = "toml::Table")]
pub struct VariantTable {
    pub local_packages: BTreeSet<String>,
    /// Local kits the variant installs packages from.
    pub kits: BTreeSet<String>,
    pub manifest: BuildVariant,
}

/// Every key of `[variant]`. `deny_unknown_fields` does not work through `#[serde(flatten)]`,
/// so [`VariantTable`] checks its keys against this list before parsing.
#[derive(Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
#[allow(dead_code)]
struct VariantKeys {
    local_packages: Option<IgnoredAny>,
    kits: Option<IgnoredAny>,
    included_packages: Option<IgnoredAny>,
    image_format: Option<IgnoredAny>,
    image_layout: Option<IgnoredAny>,
    supported_arches: Option<IgnoredAny>,
    kernel_parameters: Option<IgnoredAny>,
    image_features: Option<IgnoredAny>,
    eif_pcie_flags: Option<IgnoredAny>,
    eif_kernel_format: Option<IgnoredAny>,
    guest_images: Option<IgnoredAny>,
    platform: Option<IgnoredAny>,
    runtime: Option<IgnoredAny>,
    family: Option<IgnoredAny>,
    version: Option<IgnoredAny>,
    flavor: Option<IgnoredAny>,
}

impl TryFrom<toml::Table> for VariantTable {
    type Error = toml::de::Error;

    fn try_from(table: toml::Table) -> Result<Self, Self::Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "kebab-case")]
        struct Raw {
            #[serde(default)]
            local_packages: BTreeSet<String>,
            #[serde(default)]
            kits: BTreeSet<String>,
            #[serde(flatten)]
            manifest: BuildVariant,
        }
        VariantKeys::deserialize(table.clone())?;
        let raw = Raw::deserialize(table)?;
        Ok(Self {
            local_packages: raw.local_packages,
            kits: raw.kits,
            manifest: raw.manifest,
        })
    }
}

#[cfg(test)]
mod test {
    use super::*;

    /// [`VariantKeys`] lists every `BuildVariant` field: the literal below stops compiling when
    /// one is added, and every key it serializes to must be accepted.
    #[test]
    fn variant_keys_cover_build_variant() {
        let manifest = BuildVariant {
            included_packages: Some(vec!["a".into()]),
            image_format: Some(buildsys::manifest::ImageFormat::Raw),
            image_layout: Default::default(),
            supported_arches: Some([buildsys::manifest::SupportedArch::X86_64].into()),
            kernel_parameters: Some(vec!["quiet".into()]),
            image_features: Some([(ImageFeature::GrubSetPrivateVar, true)].into()),
            eif_pcie_flags: Some(1),
            eif_kernel_format: Some(buildsys::manifest::EifKernelFormat::Bzimage),
            guest_images: Some([("guest".to_string(), PathBuf::from("/guest"))].into()),
            platform: Some("aws".into()),
            runtime: Some("k8s".into()),
            family: Some("aws-k8s".into()),
            version: Some("1.31".into()),
            flavor: Some("nvidia".into()),
        };
        let mut table = toml::Table::try_from(&manifest).unwrap();
        table.insert("local-packages".into(), toml::Value::Array(Vec::new()));
        table.insert("kits".into(), toml::Value::Array(Vec::new()));
        let parsed = VariantTable::try_from(table).unwrap();
        assert_eq!(parsed.manifest, manifest);
    }

    #[test]
    fn source_alias_accepts_bundle_options() {
        let sha = "a".repeat(128);
        let alias: SourceAlias = toml::from_str(&format!(
            "url = \"https://example.com/m.tar.gz\"\nref = \"sha512:{sha}\"\n\
             bundle-modules = [\"go\"]\nbundle-root-path = \"m/cmd\"\n\
             bundle-output-path = \"vendored.tar.gz\"\nforce-upstream = true\n"
        ))
        .unwrap();
        assert_eq!(alias.0.bundle_modules, Some(vec![BundleModule::Go]));
        assert_eq!(alias.0.bundle_root_path, Some(PathBuf::from("m/cmd")));
        assert_eq!(
            alias.0.bundle_output_path,
            Some(PathBuf::from("vendored.tar.gz"))
        );
        assert_eq!(alias.0.force_upstream, Some(true));
    }

    #[test]
    fn variant_rejects_unknown_keys() {
        let table: toml::Table = toml::from_str("included-packges = [\"a\"]").unwrap();
        let msg = VariantTable::try_from(table).unwrap_err().to_string();
        assert!(msg.contains("included-packges"), "{msg}");
    }
}
