//! `ProjectModel`: the typed project description that every loader produces and every transform
//! reads (docs/pint/05).
//!
//! Paths are relative to [`ProjectModel::root`] unless noted, so serialized models do not depend
//! on where the project is checked out.

pub(crate) mod validate;

pub use validate::{ValidateOptions, ValidationError};

use buildsys::manifest::{
    BuildVariant, ExternalFile, ImageFeature, SensitivityType, VariantSensitivity,
};
use semver::{Version, VersionReq};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

pub type PackageName = String;
pub type KitName = String;
pub type VariantName = String;
pub type VendorName = String;

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub struct ProjectModel {
    /// Absolute path of the project root.
    pub root: PathBuf,
    pub origin: Origin,
    /// Strict semver in v3; legacy projects may carry any string.
    pub release_version: String,
    pub project_vendor: VendorName,
    pub sdk: ImageRef,
    pub vendors: BTreeMap<VendorName, Vendor>,
    /// External kits, available to every package, kit, and variant.
    pub external_kits: Vec<ImageRef>,
    pub packages: BTreeMap<PackageName, Package>,
    pub kits: BTreeMap<KitName, Kit>,
    pub variants: BTreeMap<VariantName, Variant>,
    /// Resolved SDK and kit digests.
    pub lock: Option<Lock>,
    pub overrides: Overrides,
    pub storage: StorageConfig,
    pub layout: Layout,
}

/// Which loader produced the model.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "kebab-case", tag = "kind")]
pub enum Origin {
    Legacy { schema_version: u32 },
    V3,
}

/// An image (the SDK or a kit) resolved through a vendor's registry.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub struct ImageRef {
    pub name: String,
    pub vendor: VendorName,
    pub version: VersionReq,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Vendor {
    pub registry: String,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub struct Package {
    pub name: PackageName,
    /// `build-package.package-name`, or the package name.
    pub rpm_name: String,
    pub dir: PathBuf,
    /// Relative to `dir`.
    pub spec: PathBuf,
    pub depends: BTreeSet<PackageName>,
    /// Local kits whose packages the build requires.
    pub kits: BTreeSet<KitName>,
    pub external_files: Vec<ExternalFile>,
    /// Relative to the sources directory ([`Layout::sources`]).
    pub source_groups: Vec<PathBuf>,
    pub variant_sensitive: Option<VariantSensitivity>,
    pub package_features: Vec<ImageFeature>,
    pub module_signing: bool,
    pub releases_url: Option<String>,
    pub inputs: InputSet,
}

/// The files a package build reads, relative to the project root, sorted.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(rename_all = "kebab-case")]
pub struct InputSet {
    pub files: Vec<PathBuf>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub struct Kit {
    pub name: KitName,
    pub vendor: VendorName,
    pub dir: PathBuf,
    pub packages: BTreeSet<PackageName>,
    /// Local kits this kit depends on.
    pub kits: BTreeSet<KitName>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub struct Variant {
    pub name: VariantName,
    pub dir: PathBuf,
    /// The `build-variant` manifest, reused verbatim from buildsys.
    pub manifest: BuildVariant,
    /// In-repo packages built for the variant (before transitive closure).
    pub local_packages: BTreeSet<PackageName>,
    /// Local kits the variant installs packages from. Every external kit is always available.
    pub kits: BTreeSet<KitName>,
}

/// A reference to a kit by vendor and name.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "kebab-case")]
pub struct KitDep {
    pub vendor: VendorName,
    pub name: KitName,
}

/// The SDK and kit digests that edo resolved, keyed by address (`//<sdk>`, `//kits/<v>/<k>`).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub struct Lock {
    pub digest: String,
    pub images: BTreeMap<String, LockedImage>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub struct LockedImage {
    pub kind: String,
    pub uri: String,
    pub digest: String,
}

/// `Twoliter.override.toml`, `--override`, and `--vendor`, merged.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Overrides {
    /// Registry redirects by vendor name.
    #[serde(default)]
    pub vendor: BTreeMap<VendorName, Vendor>,
    /// Pins of external kits.
    #[serde(default)]
    pub kit_override: Vec<ImagePin>,
    /// Pin of the SDK.
    #[serde(default)]
    pub sdk_override: Option<ImagePin>,
    /// Per-image redirects by vendor, then image name: a legacy `Twoliter.override`, or
    /// `[image.<vendor>.<name>]` in `Twoliter.override.toml`. They win over [`Self::vendor`].
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub image: BTreeMap<VendorName, BTreeMap<String, ImageOverride>>,
}

/// Where one image is pulled from instead of `<vendor registry>/<name>`.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct ImageOverride {
    /// The registry to use instead of the vendor's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registry: Option<String>,
    /// The repository name to use instead of the image name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

impl Overrides {
    pub fn is_empty(&self) -> bool {
        self.vendor.is_empty()
            && self.kit_override.is_empty()
            && self.sdk_override.is_none()
            && self.image.is_empty()
    }

    /// The per-image redirect of image `name` from `vendor`, if any.
    pub fn image(&self, vendor: &str, name: &str) -> Option<&ImageOverride> {
        self.image.get(vendor).and_then(|images| images.get(name))
    }

    /// The pin for the external kit `vendor/name`, if any.
    pub fn kit(&self, vendor: &str, name: &str) -> Option<&ImagePin> {
        self.kit_override
            .iter()
            .find(|pin| pin.vendor == vendor && pin.name == name)
    }
}

/// A kit or SDK pinned to a digest or a local OCI archive. Exactly one of `digest` and
/// `local_path` is set; override files resolve `local_path` against their own directory.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct ImagePin {
    pub name: String,
    pub vendor: VendorName,
    pub version: Version,
    #[serde(default)]
    pub digest: Option<String>,
    #[serde(default)]
    pub local_path: Option<PathBuf>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
#[serde(rename_all = "kebab-case")]
pub struct StorageConfig {
    pub lookaside: Option<Lookaside>,
    /// An edo cache element (`kind` plus backend options).
    pub build_cache: Option<CacheSpec>,
    pub output_cache: Option<CacheSpec>,
}

/// Where external files are fetched from before falling back to their upstream URL.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "kebab-case", untagged, deny_unknown_fields)]
pub enum Lookaside {
    /// The legacy HTTP lookaside cache, e.g. `https://cache.bottlerocket.aws`.
    Http { url: String },
    /// An S3 bucket used as an edo source cache.
    S3 {
        bucket: String,
        #[serde(default)]
        prefix: Option<String>,
    },
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub struct CacheSpec {
    pub kind: String,
    #[serde(flatten)]
    pub config: BTreeMap<String, serde_json::Value>,
}

/// The directories, relative to the root, that hold each kind of project item.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "kebab-case", default, deny_unknown_fields)]
pub struct Layout {
    pub packages: PathBuf,
    pub kits: PathBuf,
    pub variants: PathBuf,
    pub sources: PathBuf,
}

impl Default for Layout {
    fn default() -> Self {
        Self {
            packages: "packages".into(),
            kits: "kits".into(),
            variants: "variants".into(),
            sources: "sources".into(),
        }
    }
}

impl ProjectModel {
    /// Resolves a root-relative path.
    pub fn path(&self, rel: impl AsRef<Path>) -> PathBuf {
        self.root.join(rel)
    }

    /// The external kit `vendor/name`, if declared.
    pub fn external_kit(&self, vendor: &str, name: &str) -> Option<&ImageRef> {
        self.external_kits
            .iter()
            .find(|k| k.vendor == vendor && k.name == name)
    }

    /// `roots` plus every local kit they transitively depend on.
    pub fn kit_closure<'a>(
        &self,
        roots: impl IntoIterator<Item = &'a KitName>,
    ) -> BTreeSet<KitName> {
        closure(roots, |name| self.kits.get(name).map(|kit| &kit.kits))
    }

    /// The effective registry of a vendor, after overrides.
    pub fn registry(&self, vendor: &str) -> Option<&str> {
        self.overrides
            .vendor
            .get(vendor)
            .or_else(|| self.vendors.get(vendor))
            .map(|v| v.registry.as_str())
    }

    /// Where image `name` from `vendor` is pulled from after overrides, as
    /// `(registry, repository)`, or `None` for an unknown vendor without an image override.
    pub fn image_location<'a>(&'a self, vendor: &str, name: &'a str) -> Option<(&'a str, &'a str)> {
        let image = self.overrides.image(vendor, name);
        let registry = image
            .and_then(|o| o.registry.as_deref())
            .or_else(|| self.registry(vendor))?;
        let repo = image.and_then(|o| o.name.as_deref()).unwrap_or(name);
        Some((registry, repo))
    }

    /// The lock file the project's origin uses.
    pub fn lock_file(&self) -> &'static str {
        match self.origin {
            Origin::Legacy { .. } => crate::load::v3::TWOLITER_LOCK,
            Origin::V3 => crate::load::v3::EDO_LOCK,
        }
    }

    /// The model with what depends on its front-end and checkout taken out, so that the models of
    /// one project in two formats compare equal: the origin and root are cleared, override paths
    /// are made relative to the root, unordered lists are sorted, and each package's inputs drop
    /// the file that describes the package (`Cargo.toml` or `package.toml`).
    pub fn normalized(&self) -> ProjectModel {
        let mut model = self.clone();
        model.origin = Origin::V3;
        model.root = PathBuf::new();
        model
            .external_kits
            .sort_by(|a, b| (&a.vendor, &a.name).cmp(&(&b.vendor, &b.name)));
        model
            .overrides
            .kit_override
            .sort_by(|a, b| (&a.vendor, &a.name).cmp(&(&b.vendor, &b.name)));
        let pins = model
            .overrides
            .kit_override
            .iter_mut()
            .chain(model.overrides.sdk_override.as_mut());
        for pin in pins {
            if let Some(local) = &mut pin.local_path
                && let Ok(rel) = local.strip_prefix(&self.root)
            {
                *local = rel.to_path_buf();
            }
        }
        for pkg in model.packages.values_mut() {
            let item_files = [
                pkg.dir.join(crate::load::legacy::cargo::CARGO_TOML),
                pkg.dir.join(crate::load::v3::PACKAGE_TOML),
            ];
            pkg.inputs.files.retain(|f| !item_files.contains(f));
        }
        model
    }

    /// `roots` plus every in-repo package they transitively depend on.
    pub fn package_closure<'a>(
        &self,
        roots: impl IntoIterator<Item = &'a PackageName>,
    ) -> BTreeSet<PackageName> {
        closure(roots, |name| {
            self.packages.get(name).map(|pkg| &pkg.depends)
        })
    }

    /// The local kits a package build requires: its own and those its dependencies require.
    pub fn package_kits(&self, package: &Package) -> BTreeSet<KitName> {
        let mut kits: BTreeSet<&KitName> = package.kits.iter().collect();
        for dep in self.package_closure(&package.depends) {
            if let Some(pkg) = self.packages.get(&dep) {
                kits.extend(pkg.kits.iter());
            }
        }
        self.kit_closure(kits)
    }

    /// The key that separates builds of `package` for `variant`, or `None` when the package is
    /// not variant-sensitive (docs/pint/08, "Variant sensitivity").
    pub fn sensitivity_key(
        &self,
        package: &Package,
        variant: &Variant,
    ) -> Result<Option<String>, bottlerocket_variant::error::Error> {
        let Some(sensitivity) = &package.variant_sensitive else {
            return Ok(None);
        };
        let parsed = bottlerocket_variant::Variant::new(&variant.name)?
            .with_overrides(&variant.attribute_overrides())?;
        Ok(match sensitivity {
            VariantSensitivity::Any(false) => None,
            VariantSensitivity::Any(true) => Some(variant.name.clone()),
            VariantSensitivity::Specific(SensitivityType::Platform) => {
                Some(parsed.platform().to_string())
            }
            VariantSensitivity::Specific(SensitivityType::Runtime) => {
                Some(parsed.runtime().to_string())
            }
            VariantSensitivity::Specific(SensitivityType::Family) => {
                Some(parsed.family().to_string())
            }
            VariantSensitivity::Specific(SensitivityType::Flavor) => Some(
                parsed
                    .variant_flavor()
                    .unwrap_or(bottlerocket_variant::DEFAULT_VARIANT_FLAVOR)
                    .to_string(),
            ),
        })
    }
}

/// The transitive closure of `roots` over `edges`. Names without an entry have no edges.
fn closure<'r, 'e>(
    roots: impl IntoIterator<Item = &'r String>,
    edges: impl Fn(&str) -> Option<&'e BTreeSet<String>>,
) -> BTreeSet<String> {
    let mut closure = BTreeSet::new();
    let mut queue: Vec<String> = roots.into_iter().cloned().collect();
    while let Some(name) = queue.pop() {
        if let Some(next) = edges(&name) {
            queue.extend(next.iter().filter(|n| !closure.contains(*n)).cloned());
        }
        closure.insert(name);
    }
    closure
}

impl Variant {
    /// The variants whose images this one embeds (`guest-images`).
    pub fn guest_names(&self) -> BTreeSet<VariantName> {
        self.manifest
            .guest_images
            .iter()
            .flatten()
            .map(|(name, _)| name.clone())
            .collect()
    }

    /// The RPM macros and bconds that describe the variant to a package build: for
    /// `Some(dimension)`, only that dimension's `%_cross_variant_<dim>` macro and
    /// `%bcond_without <value>_<dim>`; for `None`, everything `rpm-macros-and-bconds` writes,
    /// image-feature bconds included. Returns `(macros, bconds)`.
    pub fn rpm_macros(
        &self,
        dimension: Option<SensitivityType>,
    ) -> Result<(String, String), bottlerocket_variant::error::Error> {
        let parsed = bottlerocket_variant::Variant::new(&self.name)?
            .with_overrides(&self.attribute_overrides())?;
        let flavor = parsed.variant_flavor();
        let bcond = |value: &str, dim: &str| {
            format!(
                "%bcond_without {}_{dim}\n",
                value.to_lowercase().replace('-', "_")
            )
        };
        let dims = [
            (
                SensitivityType::Platform,
                "platform",
                parsed.platform(),
                parsed.platform(),
            ),
            (
                SensitivityType::Runtime,
                "runtime",
                parsed.runtime(),
                parsed.runtime(),
            ),
            (
                SensitivityType::Family,
                "family",
                parsed.family(),
                parsed.family(),
            ),
            (
                SensitivityType::Flavor,
                "flavor",
                flavor.unwrap_or("none"),
                flavor.unwrap_or("no"),
            ),
        ];
        let mut macros = String::new();
        let mut bconds = String::new();
        if dimension.is_none() {
            macros.push_str(&format!("%_cross_variant {}\n", self.name));
        }
        for (dim, name, macro_value, bcond_value) in dims {
            if dimension.is_none_or(|d| d == dim) {
                macros.push_str(&format!("%_cross_variant_{name} {macro_value}\n"));
                bconds.push_str(&bcond(bcond_value, name));
            }
        }
        if dimension.is_none() {
            macros.push_str("%_topdir /home/builder/rpmbuild\n");
            let features = self.manifest.resolved_image_features();
            // In the order `rpm-macros-and-bconds` writes them.
            for feature in [
                ImageFeature::Fips,
                ImageFeature::NvidiaDualBranch,
                ImageFeature::UefiSecureBoot,
                ImageFeature::XfsDataPartition,
                ImageFeature::ErofsRootPartition,
                ImageFeature::InPlaceUpdates,
                ImageFeature::HostContainers,
                ImageFeature::ExternalKmodDevelopment,
                ImageFeature::EncryptedStorage,
                ImageFeature::EphemeralEncryptionKeys,
                ImageFeature::StandaloneImage,
            ] {
                if features.contains(&feature) {
                    bconds.push_str(&format!(
                        "%bcond_without {}\n",
                        feature.to_string().to_lowercase()
                    ));
                }
            }
            if self.manifest.image_format == Some(buildsys::manifest::ImageFormat::Uki) {
                bconds.push_str("%bcond_without uki_image\n");
            }
        }
        Ok((macros, bconds))
    }

    /// The `platform`/`runtime`/`family`/`version`/`flavor` overrides from the manifest.
    pub fn attribute_overrides(&self) -> bottlerocket_variant::VariantOverrides {
        bottlerocket_variant::VariantOverrides {
            platform: self.manifest.platform.clone(),
            runtime: self.manifest.runtime.clone(),
            family: self.manifest.family.clone(),
            version: self.manifest.version.clone(),
            flavor: self.manifest.flavor.clone(),
        }
    }
}
