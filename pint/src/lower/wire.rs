//! The element configs that lowering writes and transforms read.

use crate::model::{ImageRef, Kit, KitDep, Lookaside, Package, Variant};
use buildsys::manifest::ExternalFile;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Project-wide values every transform may read.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub struct ProjectInfo {
    pub release_version: String,
    pub project_vendor: String,
    pub sdk: ImageRef,
}

/// A dependency on another element: its model name and edo address.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub struct Named {
    pub name: String,
    pub addr: String,
}

/// The `rpm` transform. Source scopes: `package` (the package directory), `files` (external
/// files), `kits` (external kits), and `sources` (the `sources/` tree, with source groups).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub struct RpmConfig {
    pub project: ProjectInfo,
    pub package: Package,
    /// Set for a variant-sensitive instance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variant_scope: Option<VariantScope>,
    /// Every package the build requires, transitively.
    pub depends: Vec<Named>,
    /// Every local kit the build requires, transitively.
    pub local_kits: Vec<Named>,
    pub external_kits: Vec<KitDep>,
    /// The `cargo-vendor` transform of the `sources/` workspace.
    pub vendored: Option<String>,
    /// The `go-vendor` transform of the Go modules in `sources/`, overlaid on it, as
    /// twoliter's `fetch-vendored` writes their `vendor/` directories into it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub go_vendored: Option<String>,
    /// The `bundle-modules` transforms of the package's external files.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bundles: Vec<String>,
}

/// What a variant-sensitive instance builds for: its key, and the variant's RPM macros and
/// bconds for the package's sensitivity ([`crate::model::Variant::rpm_macros`]).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub struct VariantScope {
    pub key: String,
    /// Appended to the builder's `.rpmmacros`.
    pub macros: String,
    /// Prepended to the spec, as `build-metadata-rpm` does with `generated.bconds`.
    pub bconds: String,
}

/// The `bundle-modules` transform. Source scope: `file` (the external file).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub struct BundleConfig {
    /// The external file, with its `bundle-*` options.
    pub file: ExternalFile,
    /// Its name in the package directory.
    pub file_name: PathBuf,
    /// The archive the vendoring writes, relative to the package directory.
    pub output: PathBuf,
}

/// The `kit` transform. Source scopes: `kits` (external kits) and `sdk`.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub struct KitConfig {
    pub project: ProjectInfo,
    pub kit: Kit,
    /// The packages the kit ships.
    pub packages: Vec<Named>,
    /// Every local kit the kit depends on, transitively.
    pub local_kits: Vec<Named>,
    pub external_kits: Vec<KitDep>,
}

/// The `variant-repo` and `variant-image` transforms. Source scopes: `kits` (external kits)
/// and `sdk`.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub struct VariantConfig {
    pub project: ProjectInfo,
    pub variant: Variant,
    /// The transitive closure of the variant's local packages.
    pub packages: Vec<Named>,
    /// The RPM names `fetch-variant-rpms` installs as `bottlerocket-<name>`: the manifest's
    /// `included-packages`, with local packages mapped to their RPM name.
    pub installed: Vec<String>,
    /// Every local kit the variant uses, transitively.
    pub local_kits: Vec<Named>,
    pub external_kits: Vec<KitDep>,
    /// The `variant-repo` element, which `variant-image` depends on.
    pub repo: String,
    /// The variants whose images this one embeds, from `guest-images`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub guests: Vec<Guest>,
}

/// A variant whose images another variant embeds.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub struct Guest {
    pub name: String,
    /// Where the host's rootfs holds the images.
    pub install_path: PathBuf,
    /// The guest's `variant-image` element.
    pub addr: String,
}

/// The `lookaside` source.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub struct LookasideConfig {
    pub file: ExternalFile,
    pub lookaside: Option<Lookaside>,
}
