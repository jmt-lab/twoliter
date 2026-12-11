//! The element configs that lowering writes and transforms read.

use crate::model::{ImageRef, Kit, KitDep, Lookaside, Package, Variant};
use buildsys::manifest::ExternalFile;
use serde::{Deserialize, Serialize};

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
    pub sensitivity_key: Option<String>,
    /// Every package the build requires, transitively.
    pub depends: Vec<Named>,
    /// Every local kit the build requires, transitively.
    pub local_kits: Vec<Named>,
    pub external_kits: Vec<KitDep>,
    /// The `cargo-vendor` transform of the `sources/` workspace.
    pub vendored: Option<String>,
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
}

/// The `lookaside` source.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub struct LookasideConfig {
    pub file: ExternalFile,
    pub lookaside: Option<Lookaside>,
}
