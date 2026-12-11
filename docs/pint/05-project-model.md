# ProjectModel: the intermediate representation

## Why

The PoC converts each TOML file directly into an edo `Schema`. That ties the transforms to one
on-disk format. pint inserts a typed model between loading and lowering:

```
loader (legacy | v3)  ──►  ProjectModel  ──►  lower::to_edo(&ProjectModel) -> edo::Schema
```

- Transforms and lowering only see `ProjectModel`. Supporting a format means writing a loader.
- `pint migrate` is `ProjectModel -> v3 files` ([07](07-schema-v3.md)).
- The model is serializable (serde, JSON) for `pint debug model` and for golden tests.

## Shape

```rust
pub struct ProjectModel {
    pub root: PathBuf,
    pub origin: Origin,                 // Legacy { schema_version: u32 } | V3
    pub release_version: ReleaseVersion,// string; strict semver only enforced by v3 loader
    pub project_vendor: String,
    pub sdk: ImageRef,
    pub vendors: BTreeMap<VendorName, Vendor>,
    pub external_kits: Vec<ImageRef>,
    pub packages: BTreeMap<PackageName, Package>,
    pub kits: BTreeMap<KitName, Kit>,
    pub variants: BTreeMap<VariantName, Variant>,
    pub lock: Option<LockedImages>,     // sdk + kit digests (Twoliter.lock or edo.lock.json)
    pub overrides: Overrides,           // Twoliter.override / --vendor / --override
    pub storage: StorageConfig,         // lookaside, build/output caches
}

pub struct ImageRef { pub name: String, pub vendor: VendorName, pub version: VersionReq }

pub struct Package {
    pub name: PackageName,              // cargo name
    pub rpm_name: String,               // build-package.package-name or name
    pub dir: PathBuf,
    pub spec: PathBuf,
    pub depends: BTreeSet<PackageName>,
    pub external_files: Vec<ExternalFile>,
    pub source_groups: Vec<PathBuf>,    // relative to <root>/sources
    pub variant_sensitive: Option<VariantSensitivity>,
    pub package_features: Vec<ImageFeature>,
    pub module_signing: bool,
    pub releases_url: Option<String>,
    pub inputs: InputSet,               // files hashed into the unique-id
}

pub struct ExternalFile {
    pub url: String, pub sha512: String, pub path: Option<PathBuf>,
    pub force_upstream: bool,
    pub bundle: Option<Bundle>,         // modules (go|rust), root_path, output_path
}

pub struct Kit {
    pub name: KitName, pub vendor: VendorName, pub dir: PathBuf,
    pub packages: BTreeSet<PackageName>,
    pub external_kits: Vec<ImageRef>,
}

pub struct Variant {
    pub name: VariantName, pub dir: PathBuf,
    pub manifest: buildsys::manifest::BuildVariant, // reused verbatim, see below
    pub local_packages: BTreeSet<PackageName>,
    pub kits: Vec<KitDep>,              // local or external
}
```

## Reuse rules

- Domain types come from the existing crates instead of being redefined. That covers
  `ImageFeature`, `ImageLayout`, `PartitionPlan`, `SupportedArch`, `ImageFormat`,
  `EifKernelFormat`, `VariantSensitivity` (`buildsys::manifest`) and the variant string parsing
  (`bottlerocket-variant`). The PoC copied these into `src/model/` and `src/variant/`, and pint
  must not.
- Where a buildsys type is too tied to Cargo metadata, it is split inside buildsys into a pure
  data type, which pint uses, and the Cargo-reading code, which stays in buildsys.

## Validation

`ProjectModel::validate()` runs after either loader and checks:
- every `depends`, kit package, and variant package resolves;
- the package dependency graph has no cycles;
- every vendor reference exists;
- `validate_image_features` and `resolved_image_layout` (from buildsys) pass for each variant;
- external kits are present in `lock` unless running `pint update`.

## Lowering to edo

`lower::to_edo` produces the addresses described in the PoC's architecture document, unchanged
so the PoC transforms port directly:

| Addr | Kind |
|---|---|
| `//<sdk>` | `image` requirement via `//vendor/<v>-sdk` |
| `//vendor/<v>` / `//vendor/<v>-sdk` | `kit-image` / `image` vendors |
| `//kits/<vendor>/<name>` | `kit-image` source (external) or `kit` transform (local) |
| `//packages/<name>` | `rpm` transform |
| `//variants/<name>` (+ `/repo`, `/eif`, `/kmodkit`, `/migrations`, `/repack`) | variant transforms |
| `//sdk-isolated/<sdk>`, `//sdk-open/<sdk>` | container environments (network off / on), keyed by the SDK digest ([08](08-transforms.md#environments)) |
| `//edo-source-cache/{kit-image,lookaside}` | source caches |
