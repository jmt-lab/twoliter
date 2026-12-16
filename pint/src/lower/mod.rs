//! Lowering a [`ProjectModel`] into an edo [`Schema`] (docs/pint/05, "Lowering to edo").
//!
//! | Addr | Kind |
//! |---|---|
//! | `//<sdk>` | `image` requirement via `//vendor/<v>-sdk` |
//! | `//vendor/<v>`, `//vendor/<v>-sdk` | `kit-image` / `image` vendors |
//! | `//kits/<v>/<k>` | `kit-image` requirement (external) or `kit` transform (local) |
//! | `//packages/<p>`, `//packages/<p>@<key>` | `rpm` transform |
//! | `//packages/<p>/bundle/<file>` | `bundle-modules` transform, for an external file with `bundle-modules` |
//! | `//variants/<v>`, `//variants/<v>/repo` | `variant-image`, `variant-repo` transforms |
//! | `//sdk-isolated[/<sdk>]`, `//sdk-open[/<sdk>]` | container environments (network off / on), keyed by the SDK image ([`sdk_token`]) |
//! | `//edo-source-cache/lookaside` | S3 source cache for external files |
//!
//! Each transform's config carries the [`wire`] type its transform deserializes, so transforms
//! read the model rather than a format of their own.

pub mod wire;

use crate::model::{ImagePin, KitDep, Lookaside, ProjectModel};
use edo::context::{Addr, Cache, Element, Requirement, Schema, SchemaVersion, SourceMap};
use serde::Serialize;
use serde_json::{Value, json};
use snafu::{ResultExt, Snafu};
use std::collections::BTreeMap;
use wire::{KitConfig, Named, ProjectInfo, RpmConfig, VariantConfig};

pub const SDK_ISOLATED: &str = "//sdk-isolated";
pub const SDK_OPEN: &str = "//sdk-open";
/// The project root, in the config of transforms that read project files at build time. It is
/// outside their wire config, so their unique-ids do not depend on the checkout location.
pub const PROJECT_ROOT: &str = "project-root";
/// The project's `sources/` tree, staged into packages that use source groups.
pub const SOURCES: &str = "//sources";
/// `pint check licenses`: `cargo deny` over the `sources/` workspace, in the SDK.
pub const CHECK_LICENSES: &str = "//checks/licenses";
/// The file in [`CHECK_LICENSES`]'s output when the check failed but failures were allowed.
pub const LICENSE_CHECK_FAILED: &str = "license-check-failed";
/// `pint boot-config create`: `bootconfig -a` of `bootconfig-input` into `bootconfig.data`.
pub const BOOT_CONFIG_CREATE: &str = "//checks/boot-config";
/// `pint boot-config validate`: `bootconfig -l` of `bootconfig.data`.
pub const BOOT_CONFIG_VALIDATE: &str = "//checks/boot-config-validate";
/// The context argument that lets `pint check licenses` pass when the check fails.
pub const ARG_ALLOW_FAILED_LICENSE_CHECK: &str = "allow-failed-license-check";
/// `BOOT_CONFIG_INPUT`, relative to the project.
pub const BOOT_CONFIG_INPUT: &str = "bootconfig-input";
/// `BOOT_CONFIG`, relative to the project.
pub const BOOT_CONFIG: &str = "bootconfig.data";
const BOOT_CONFIG_INPUT_SOURCE: &str = "//checks/bootconfig-input";
const BOOT_CONFIG_SOURCE: &str = "//checks/bootconfig-data";
/// `cargo vendor` of `sources/Cargo.toml`, staged next to [`SOURCES`].
pub const SOURCES_VENDOR: &str = "//sources/vendor";
/// The `sdk-task` transform vendoring the Go modules in `sources/`.
pub const SOURCES_GO_VENDOR: &str = "//sources/go-vendor";

/// Container settings matching `build.Dockerfile` builds; an `edo.toml` overlay can override
/// them under `[config.container]`.
fn container_defaults() -> Value {
    json!({
        "pids_limit": -1,
        "ulimits": ["nproc=65535:65535", "nofile=524288:524288"],
    })
}

#[derive(Debug, Snafu)]
#[snafu(visibility(pub(crate)))]
pub enum Error {
    #[snafu(display("invalid address '{addr}': {source}"))]
    Addr {
        addr: String,
        source: Box<edo::context::ContextError>,
    },

    #[snafu(display("failed to serialize the config of {addr}: {source}"))]
    Config {
        addr: String,
        source: serde_json::Error,
    },

    #[snafu(display("package `{package}` bundles the modules of {url}: {source}"))]
    Bundle {
        package: String,
        url: String,
        source: buildsys::lookaside::Error,
    },

    #[snafu(display("variant `{variant}`: {source}"))]
    Sensitivity {
        variant: String,
        source: bottlerocket_variant::error::Error,
    },

    #[snafu(display(
        "variants `{first}` and `{second}` need different builds of the dependencies of \
         {addr}; give its variant-sensitivity the granularity of its dependencies'"
    ))]
    InstanceConflict {
        addr: String,
        first: String,
        second: String,
    },
}

pub type Result<T> = std::result::Result<T, Error>;

pub fn sdk_addr(model: &ProjectModel) -> String {
    format!("//{}", model.sdk.name)
}

/// A short token identifying the SDK image the build uses: its pinned or locked digest, or for
/// a `local-path` pin, the archive's path, size, and mtime. `None` until the SDK is resolved.
///
/// edo names the container image it loads after the environment's address and reuses an image
/// of that name without comparing contents, so the environments carry this token.
pub fn sdk_token(model: &ProjectModel) -> Option<String> {
    use sha2_0_11::{Digest, Sha256};
    let digest = match &model.overrides.sdk_override {
        Some(pin) => match (&pin.digest, &pin.local_path) {
            (Some(digest), _) => digest.clone(),
            (None, Some(local)) => {
                let path = model.path(local);
                let meta = std::fs::metadata(&path).ok();
                let mtime = meta
                    .as_ref()
                    .and_then(|m| m.modified().ok())
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_nanos())
                    .unwrap_or_default();
                let len = meta.map(|m| m.len()).unwrap_or_default();
                let mut hasher = Sha256::new();
                hasher.update(format!("{}\0{len}\0{mtime}", path.display()).as_bytes());
                hex::encode(hasher.finalize())
            }
            (None, None) => return None,
        },
        None => model
            .lock
            .as_ref()?
            .images
            .get(&sdk_addr(model))?
            .digest
            .clone(),
    };
    let hex: String = digest
        .rsplit(':')
        .next()
        .unwrap_or_default()
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .take(16)
        .collect();
    (!hex.is_empty()).then_some(hex)
}

/// The addresses of the network-isolated and network-enabled SDK environments.
pub fn environment_addrs(model: &ProjectModel) -> (String, String) {
    match sdk_token(model) {
        Some(token) => (
            format!("{SDK_ISOLATED}/{token}"),
            format!("{SDK_OPEN}/{token}"),
        ),
        None => (SDK_ISOLATED.to_string(), SDK_OPEN.to_string()),
    }
}

pub fn kit_addr(vendor: &str, name: &str) -> String {
    format!("//kits/{vendor}/{name}")
}

/// `//packages/<name>`, or `//packages/<name>@<key>` for a variant-sensitive instance.
pub fn package_addr(name: &str, key: Option<&str>) -> String {
    match key {
        Some(key) => format!("//packages/{name}@{key}"),
        None => format!("//packages/{name}"),
    }
}

/// The address of the build of package `name` that `variant` installs: its keyed instance when
/// the package is variant-sensitive there, else the shared `//packages/<name>`.
pub fn package_instance_addr(
    model: &ProjectModel,
    name: &str,
    variant: &crate::model::Variant,
) -> Result<String> {
    Ok(package_addr(
        name,
        instance_key(model, name, variant)?.as_deref(),
    ))
}

/// The key of the build of package `name` that `variant` uses, or `None` for the shared
/// build. A variant-sensitive package is keyed by its own sensitivity key, extended by the
/// keys of the dependencies it builds against when those differ, so that variants that
/// share the package's key but not its dependencies' get separate builds.
fn instance_key(
    model: &ProjectModel,
    name: &str,
    variant: &crate::model::Variant,
) -> Result<Option<String>> {
    let Some(pkg) = model.packages.get(name) else {
        return Ok(None);
    };
    let Some(own) = model
        .sensitivity_key(pkg, variant)
        .context(SensitivitySnafu {
            variant: &variant.name,
        })?
    else {
        return Ok(None);
    };
    let mut parts = vec![own];
    for dep in model.package_closure(&pkg.depends) {
        if let Some(key) = instance_key(model, &dep, variant)?
            && !parts.contains(&key)
        {
            parts.push(key);
        }
    }
    Ok(Some(parts.join("+")))
}

/// The dependencies a package instance builds against, and the variant it builds for.
type Instance = (Vec<Named>, Option<wire::VariantScope>);

/// The variant macros of the instance `key` of `pkg` that `variant` installs. Only the
/// package's own sensitivity selects macros; the keys of its dependencies only select inputs.
fn variant_scope(
    pkg: &crate::model::Package,
    variant: &crate::model::Variant,
    key: &str,
) -> Result<wire::VariantScope> {
    use buildsys::manifest::VariantSensitivity;
    let dimension = match &pkg.variant_sensitive {
        Some(VariantSensitivity::Specific(dim)) => Some(*dim),
        _ => None,
    };
    let (macros, bconds) = variant.rpm_macros(dimension).context(SensitivitySnafu {
        variant: &variant.name,
    })?;
    Ok(wire::VariantScope {
        key: key.to_string(),
        macros,
        bconds,
    })
}

pub fn variant_addr(name: &str) -> String {
    format!("//variants/{name}")
}

pub fn variant_repo_addr(name: &str) -> String {
    format!("//variants/{name}/repo")
}

pub fn variant_migrations_addr(name: &str) -> String {
    format!("//variants/{name}/migrations")
}

pub fn variant_kmodkit_addr(name: &str) -> String {
    format!("//variants/{name}/kmodkit")
}

pub fn variant_repack_addr(name: &str) -> String {
    format!("//variants/{name}/repack")
}

pub(crate) fn addr(s: &str) -> Result<Addr> {
    Addr::parse(s)
        .map_err(Box::new)
        .context(AddrSnafu { addr: s })
}

fn config<T: Serialize>(at: &str, value: &T) -> Result<BTreeMap<String, Value>> {
    let value = serde_json::to_value(value).context(ConfigSnafu { addr: at })?;
    Ok(match value {
        Value::Object(map) => map.into_iter().collect(),
        other => BTreeMap::from([("value".to_string(), other)]),
    })
}

/// Builds the element at `at`. `environment` is an address.
fn element(
    at: &str,
    kind: &str,
    environment: Option<&str>,
    source: Option<SourceMap>,
    config: BTreeMap<String, Value>,
) -> Result<Element> {
    Ok(Element::builder()
        .addr(addr(at)?)
        .kind(kind)
        .maybe_environment(environment.map(addr).transpose()?)
        .maybe_source(source)
        .config(config)
        .build())
}

fn scopes(scopes: Vec<(&str, Vec<String>)>) -> Result<SourceMap> {
    let mut map = BTreeMap::new();
    for (name, addrs) in scopes {
        if addrs.is_empty() {
            continue;
        }
        let addrs = addrs.iter().map(|a| addr(a)).collect::<Result<Vec<_>>>()?;
        map.insert(name.to_string(), addrs);
    }
    Ok(SourceMap::Unresolved(map))
}

/// What lowering takes from the command line rather than the model.
#[derive(Debug, Clone, PartialEq)]
pub struct Options {
    /// Where image builds get their signing material.
    pub signing: crate::secrets::SigningConfig,
    /// Host directories of images to repack instead of the built ones, by variant
    /// (`pint build repack --input-dir`).
    pub repack_inputs: BTreeMap<String, std::path::PathBuf>,
}

impl Options {
    /// The defaults for `model`, with the arguments `args` (`-a KEY=VALUE`) applied.
    pub fn new(model: &ProjectModel, args: &std::collections::HashMap<String, String>) -> Self {
        Self {
            signing: crate::secrets::SigningConfig::resolve(&model.root, args),
            repack_inputs: BTreeMap::new(),
        }
    }
}

/// Lowers `model` into the schema edo builds from, with the default [`Options`].
pub fn to_edo(model: &ProjectModel) -> Result<Schema> {
    to_edo_with(model, &Options::new(model, &Default::default()))
}

/// Lowers `model` into the schema edo builds from.
pub fn to_edo_with(model: &ProjectModel, options: &Options) -> Result<Schema> {
    let (sdk_isolated, sdk_open) = environment_addrs(model);
    let mut lowering = Lowering {
        model,
        options,
        sdk_isolated,
        sdk_open,
        vendors: BTreeMap::new(),
        requires: BTreeMap::new(),
        environments: BTreeMap::new(),
        sources: BTreeMap::new(),
        transforms: BTreeMap::new(),
    };
    lowering.vendors()?;
    lowering.environments()?;
    lowering.sources_tree()?;
    for (name, keys) in lowering.package_instances()? {
        for (key, (depends, scope)) in keys {
            lowering.package(&name, key.as_deref(), depends, scope)?;
        }
    }
    for kit in model.kits.values() {
        lowering.kit(kit)?;
    }
    for variant in model.variants.values() {
        lowering.variant(variant)?;
    }
    lowering.checks()?;

    let cache_element = |at: &str, spec: &crate::model::CacheSpec| -> Result<Element> {
        Ok(Element::builder()
            .addr(addr(at)?)
            .kind(spec.kind.clone())
            .config(spec.config.clone())
            .build())
    };
    let cache = Cache::builder()
        .source(BTreeMap::new())
        .maybe_build_cache(
            model
                .storage
                .build_cache
                .as_ref()
                .map(|spec| cache_element("//edo-cache/build", spec))
                .transpose()?,
        )
        .maybe_output(
            model
                .storage
                .output_cache
                .as_ref()
                .map(|spec| cache_element("//edo-cache/output", spec))
                .transpose()?,
        );

    let mut schema = Schema::builder()
        .schema_version(SchemaVersion::V1)
        .config(BTreeMap::from([(
            "container".to_string(),
            container_defaults(),
        )]))
        .cache(cache.build())
        .vendor(lowering.vendors)
        .requires(lowering.requires)
        .environment(lowering.environments)
        .source(lowering.sources)
        .transform(lowering.transforms)
        .build();

    if let Some(Lookaside::S3 { bucket, prefix }) = &model.storage.lookaside {
        let mut cfg = BTreeMap::from([("bucket".to_string(), json!(bucket))]);
        if let Some(prefix) = prefix {
            cfg.insert("prefix".to_string(), json!(prefix));
        }
        schema.add_source_cache(
            "lookaside",
            Element::builder()
                .addr(addr("//edo-source-cache/lookaside")?)
                .kind("s3")
                .config(cfg)
                .build(),
        );
    }

    lowering_pins(model, &mut schema)?;
    schema.propagate();
    Ok(schema)
}

/// Replaces the requirement of each pinned image with a pre-resolved source at the same address,
/// so edo skips resolution for it.
fn lowering_pins(model: &ProjectModel, schema: &mut Schema) -> Result<()> {
    let mut pins: Vec<(String, &str, &ImagePin)> = model
        .overrides
        .kit_override
        .iter()
        .map(|pin| (kit_addr(&pin.vendor, &pin.name), "kit-image", pin))
        .collect();
    if let Some(pin) = &model.overrides.sdk_override {
        pins.push((sdk_addr(model), "image", pin));
    }
    for (at, kind, pin) in pins {
        let at_addr = addr(&at)?;
        schema.remove_require(&at_addr);
        let element = pin_element(model, &at_addr, kind, pin);
        schema.add_source(&at_addr, &element);
    }
    Ok(())
}

/// The kit-override pin of external kit `vendor`/`name`, as the source lowering puts in place of
/// its requirement, or `None` when the kit is not pinned.
pub fn kit_pin_element(model: &ProjectModel, vendor: &str, name: &str) -> Result<Option<Element>> {
    let Some(pin) = model
        .overrides
        .kit_override
        .iter()
        .find(|pin| pin.vendor == vendor && pin.name == name)
    else {
        return Ok(None);
    };
    let at = addr(&kit_addr(vendor, name))?;
    Ok(Some(pin_element(model, &at, "kit-image", pin)))
}

/// The pre-resolved source for `pin` at `at_addr`; `kind` is the source kind of a registry pin.
fn pin_element(model: &ProjectModel, at_addr: &Addr, kind: &str, pin: &ImagePin) -> Element {
    let (registry, repo) = model
        .image_location(&pin.vendor, &pin.name)
        .unwrap_or_default();
    if let Some(digest) = &pin.digest {
        let uri = format!("{}/{repo}:v{}", registry.trim_end_matches('/'), pin.version);
        let reference = digest.strip_prefix("sha256:").unwrap_or(digest);
        Element::builder()
            .addr(at_addr.clone())
            .kind(kind)
            .config(BTreeMap::from([
                ("uri".to_string(), json!(uri)),
                ("ref".to_string(), json!(reference)),
            ]))
            .build()
    } else {
        let path = pin
            .local_path
            .as_ref()
            .map(|p| model.path(p))
            .unwrap_or_default();
        // A kit archive goes through the `kit-image` source, which selects the platform and
        // unpacks the layers; the SDK archive is loaded into the container runtime whole.
        let kind = if kind == "kit-image" { kind } else { "local" };
        Element::builder()
            .addr(at_addr.clone())
            .kind(kind)
            .config(BTreeMap::from([(
                "path".to_string(),
                json!(path.to_string_lossy()),
            )]))
            .build()
    }
}

struct Lowering<'a> {
    model: &'a ProjectModel,
    options: &'a Options,
    sdk_isolated: String,
    sdk_open: String,
    vendors: BTreeMap<Addr, Element>,
    requires: BTreeMap<Addr, Requirement>,
    environments: BTreeMap<Addr, Element>,
    sources: BTreeMap<Addr, Element>,
    transforms: BTreeMap<Addr, Element>,
}

impl Lowering<'_> {
    fn project(&self) -> ProjectInfo {
        ProjectInfo {
            release_version: self.model.release_version.clone(),
            project_vendor: self.model.project_vendor.clone(),
            sdk: self.model.sdk.clone(),
        }
    }

    fn vendors(&mut self) -> Result<()> {
        let model = self.model;
        // Pinned images are not resolved, so the kit vendors leave them out of the kits'
        // dependencies, which the resolver could not otherwise find.
        let pins: BTreeMap<&str, String> = model
            .overrides
            .kit_override
            .iter()
            .chain(&model.overrides.sdk_override)
            .map(|pin| (pin.name.as_str(), pin.version.to_string()))
            .collect();
        for name in model.vendors.keys() {
            let registry = model.registry(name).unwrap_or_default();
            let kit_vendor = format!("//vendor/{name}");
            let mut cfg = BTreeMap::from([
                ("uri".to_string(), json!(registry)),
                ("name".to_string(), json!(name)),
            ]);
            if !pins.is_empty() {
                cfg.insert("pinned".to_string(), json!(pins));
            }
            self.vendors.insert(
                addr(&kit_vendor)?,
                element(&kit_vendor, "kit-image", None, None, cfg)?,
            );
            let sdk_vendor = format!("//vendor/{name}-sdk");
            self.vendors.insert(
                addr(&sdk_vendor)?,
                element(
                    &sdk_vendor,
                    "image",
                    None,
                    None,
                    BTreeMap::from([("uri".to_string(), json!(registry))]),
                )?,
            );
        }
        let sdk_vendor = self.image_vendor(&model.sdk, true, &pins)?;
        self.requires.insert(
            addr(&sdk_addr(model))?,
            Requirement {
                kind: "image".to_string(),
                at: model.sdk.version.clone(),
                vendor: Some(sdk_vendor),
            },
        );
        for kit in &model.external_kits {
            let vendor = self.image_vendor(kit, false, &pins)?;
            self.requires.insert(
                addr(&kit_addr(&kit.vendor, &kit.name))?,
                Requirement {
                    kind: "kit-image".to_string(),
                    at: kit.version.clone(),
                    vendor: Some(vendor),
                },
            );
        }
        Ok(())
    }

    /// The vendor that resolves `image`: its vendor's, or, for an image with a per-image
    /// redirect, a vendor of its own at `//vendor/<vendor>[-sdk]/<image>` that reads the
    /// redirected registry and repository.
    fn image_vendor(
        &mut self,
        image: &crate::model::ImageRef,
        sdk: bool,
        pins: &BTreeMap<&str, String>,
    ) -> Result<String> {
        let suffix = if sdk { "-sdk" } else { "" };
        let shared = format!("//vendor/{}{suffix}", image.vendor);
        if self
            .model
            .overrides
            .image(&image.vendor, &image.name)
            .is_none()
        {
            return Ok(shared);
        }
        let (registry, repo) = self
            .model
            .image_location(&image.vendor, &image.name)
            .unwrap_or_default();
        let at = format!("{shared}/{}", image.name);
        let repos = json!({ image.name.clone(): repo });
        let (kind, mut cfg) = match (sdk, repo == image.name) {
            (true, true) => ("image", BTreeMap::new()),
            (true, false) => (
                "image-alias",
                BTreeMap::from([("repos".to_string(), repos)]),
            ),
            (false, _) => (
                "kit-image",
                BTreeMap::from([
                    ("name".to_string(), json!(image.vendor)),
                    ("repos".to_string(), repos),
                ]),
            ),
        };
        cfg.insert("uri".to_string(), json!(registry));
        if !sdk && !pins.is_empty() {
            cfg.insert("pinned".to_string(), json!(pins));
        }
        self.vendors
            .insert(addr(&at)?, element(&at, kind, None, None, cfg)?);
        Ok(at)
    }

    fn environments(&mut self) -> Result<()> {
        let sdk = sdk_addr(self.model);
        let envs = [
            (self.sdk_isolated.clone(), false),
            (self.sdk_open.clone(), true),
        ];
        for (at, network) in envs {
            let at = at.as_str();
            let mut cfg = BTreeMap::from([("user".to_string(), json!("root"))]);
            if network {
                cfg.insert("network".to_string(), json!(true));
            }
            self.environments.insert(
                addr(at)?,
                element(
                    at,
                    "container",
                    None,
                    Some(scopes(vec![("default", vec![sdk.clone()])])?),
                    cfg,
                )?,
            );
        }
        Ok(())
    }

    /// Whether any package uses source groups, which need the `sources/` tree.
    fn uses_sources(&self) -> bool {
        self.model
            .packages
            .values()
            .any(|p| !p.source_groups.is_empty())
    }

    /// Whether the `sources/` tree is a Cargo workspace.
    fn has_sources_workspace(&self) -> bool {
        (self.model.path(&self.model.layout.sources))
            .join("Cargo.toml")
            .is_file()
    }

    /// Whether packages build from the `sources/` Cargo workspace, which then needs vendoring.
    fn vendors_sources(&self) -> bool {
        self.uses_sources() && self.has_sources_workspace()
    }

    /// A local source of the file `path`, staged at `out`.
    fn file_source(&mut self, at: &str, path: &std::path::Path, out: &str) -> Result<()> {
        self.sources.insert(
            addr(at)?,
            element(
                at,
                "local",
                None,
                None,
                BTreeMap::from([
                    ("path".to_string(), json!(path)),
                    ("out".to_string(), json!(out)),
                ]),
            )?,
        );
        Ok(())
    }

    /// An `sdk-task` transform at `at`, in the SDK `environment`.
    fn sdk_task(
        &mut self,
        at: &str,
        environment: &str,
        task: &crate::transform::sdk_task::SdkTaskConfig,
        inputs: Vec<String>,
    ) -> Result<()> {
        let sdk = vec![sdk_addr(self.model)];
        let sources = scopes(vec![("inputs", inputs), ("sdk", sdk)])?;
        self.transforms.insert(
            addr(at)?,
            element(
                at,
                "sdk-task",
                Some(environment),
                Some(sources),
                config(at, task)?,
            )?,
        );
        Ok(())
    }

    /// The SDK tasks behind `pint check licenses` and `pint boot-config` (docs/pint/10), for
    /// the projects that have their inputs.
    fn checks(&mut self) -> Result<()> {
        use crate::transform::sdk_task::SdkTaskConfig;
        let s = |v: &str| v.to_string();
        let isolated = self.sdk_isolated.clone();
        // As the `check-licenses` task, whether or not any package builds from `sources/`.
        if self.has_sources_workspace() {
            let task = SdkTaskConfig {
                script: s("check-licenses"),
                args: vec![
                    s("--sources-dir={home}/inputs/sources"),
                    format!("--failure-marker={{home}}/output/{LICENSE_CHECK_FAILED}"),
                ],
                flags: BTreeMap::from([(s(ARG_ALLOW_FAILED_LICENSE_CHECK), s("--allow-failure"))]),
                env: BTreeMap::from([(s("CARGO_HOME"), s("{home}/vendored/.cargo"))]),
                stage: BTreeMap::from([(s(SOURCES_VENDOR), s("vendored"))]),
            };
            self.sdk_task(CHECK_LICENSES, &isolated, &task, vec![s(SOURCES)])?;
        }
        let input = self.model.root.join(BOOT_CONFIG_INPUT);
        let data = self.model.root.join(BOOT_CONFIG);
        if data.is_file() {
            self.file_source(BOOT_CONFIG_SOURCE, &data, BOOT_CONFIG)?;
            let task = SdkTaskConfig {
                script: s("boot-config"),
                args: vec![
                    s("validate"),
                    format!("--config={{home}}/inputs/{BOOT_CONFIG}"),
                    format!("--list-output={{home}}/output/{BOOT_CONFIG}.list"),
                ],
                flags: BTreeMap::new(),
                env: BTreeMap::new(),
                stage: BTreeMap::new(),
            };
            self.sdk_task(
                BOOT_CONFIG_VALIDATE,
                &isolated,
                &task,
                vec![s(BOOT_CONFIG_SOURCE)],
            )?;
        }
        if input.is_file() {
            self.file_source(BOOT_CONFIG_INPUT_SOURCE, &input, BOOT_CONFIG_INPUT)?;
            let mut inputs = vec![s(BOOT_CONFIG_INPUT_SOURCE)];
            let mut args = vec![
                s("create"),
                format!("--input={{home}}/inputs/{BOOT_CONFIG_INPUT}"),
                format!("--config={{home}}/output/{BOOT_CONFIG}"),
            ];
            // `bootconfig -a` updates an existing initrd, as `boot-config` does.
            if data.is_file() {
                inputs.push(s(BOOT_CONFIG_SOURCE));
                args.push(format!("--base={{home}}/inputs/{BOOT_CONFIG}"));
            }
            let task = SdkTaskConfig {
                script: s("boot-config"),
                args,
                flags: BTreeMap::new(),
                env: BTreeMap::new(),
                stage: BTreeMap::new(),
            };
            self.sdk_task(BOOT_CONFIG_CREATE, &isolated, &task, inputs)?;
        }
        Ok(())
    }

    /// The Go modules in `sources/`, as paths relative to it, found by their `go.mod` as
    /// twoliter's `find_go_modules` finds them; `vendor/` and `target/` trees are skipped.
    fn go_modules(&self) -> Vec<String> {
        fn walk(root: &std::path::Path, dir: &std::path::Path, found: &mut Vec<String>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            let mut entries: Vec<_> = entries.filter_map(|e| e.ok()).collect();
            entries.sort_by_key(|e| e.file_name());
            for entry in entries {
                let path = entry.path();
                let name = entry.file_name();
                if path.is_dir() {
                    if !matches!(name.to_str(), Some("vendor" | "target" | ".git")) {
                        walk(root, &path, found);
                    }
                } else if name == "go.mod"
                    && let Ok(rel) = dir.strip_prefix(root)
                    && !rel.as_os_str().is_empty()
                {
                    found.push(rel.display().to_string());
                }
            }
        }
        if !self.uses_sources() {
            return Vec::new();
        }
        let root = self.model.path(&self.model.layout.sources);
        let mut found = Vec::new();
        walk(&root, &root, &mut found);
        found
    }

    fn sources_tree(&mut self) -> Result<()> {
        if !self.uses_sources() && !self.has_sources_workspace() {
            return Ok(());
        }
        let modules = self.go_modules();
        if !modules.is_empty() {
            // Not edo's `go-vendor`, which always runs `go mod vendor` and requires a `vendor/`
            // from it: a module with a go.work needs `go work vendor`, and one with no
            // dependencies has no `vendor/`.
            let s = |v: &str| v.to_string();
            let task = crate::transform::sdk_task::SdkTaskConfig {
                script: s("vendor-go-sources"),
                args: [
                    s("--sources-dir={home}/inputs/sources"),
                    s("--output-dir={home}/output"),
                ]
                .into_iter()
                .chain(modules)
                .collect(),
                flags: BTreeMap::new(),
                env: BTreeMap::from([
                    (s("GOPATH"), s("{home}/go")),
                    (s("GOCACHE"), s("/tmp/.cache")),
                ]),
                stage: BTreeMap::new(),
            };
            let open = self.sdk_open.clone();
            self.sdk_task(SOURCES_GO_VENDOR, &open, &task, vec![s(SOURCES)])?;
        }
        let path = self.model.path(&self.model.layout.sources);
        self.sources.insert(
            addr(SOURCES)?,
            element(
                SOURCES,
                "local",
                None,
                None,
                BTreeMap::from([
                    ("path".to_string(), json!(path)),
                    ("out".to_string(), json!("sources")),
                ]),
            )?,
        );
        if self.has_sources_workspace() {
            self.transforms.insert(
                addr(SOURCES_VENDOR)?,
                element(
                    SOURCES_VENDOR,
                    "cargo-vendor",
                    Some(&self.sdk_open),
                    // `cargo-vendor` finds the workspace's root `Cargo.toml` itself.
                    Some(scopes(vec![("default", vec![SOURCES.to_string()])])?),
                    BTreeMap::new(),
                )?,
            );
        }
        Ok(())
    }

    /// The instances to build of each package, with the dependencies each builds against:
    /// the shared build (`None`), which kits, non-sensitive dependents, and `pint build package`
    /// use, plus one per distinct [instance key](Self::instance_key) among the variants that
    /// install the package.
    #[allow(clippy::type_complexity)]
    fn package_instances(&self) -> Result<BTreeMap<String, BTreeMap<Option<String>, Instance>>> {
        let model = self.model;
        let mut instances: BTreeMap<String, BTreeMap<Option<String>, Instance>> = BTreeMap::new();
        for (name, pkg) in &model.packages {
            let depends = self.package_refs(model.package_closure(&pkg.depends), None)?;
            instances
                .entry(name.clone())
                .or_default()
                .insert(None, (depends, None));
        }
        // The variant each keyed instance was first derived from, to report conflicts.
        let mut origin: BTreeMap<String, &str> = BTreeMap::new();
        for variant in model.variants.values() {
            for name in model.package_closure(&variant.local_packages) {
                let Some(pkg) = model.packages.get(&name) else {
                    continue;
                };
                let Some(key) = instance_key(self.model, &name, variant)? else {
                    continue;
                };
                let depends =
                    self.package_refs(model.package_closure(&pkg.depends), Some(variant))?;
                let scope = variant_scope(pkg, variant, &key)?;
                let instance = (depends, Some(scope));
                let at = package_addr(&name, Some(&key));
                let keys = instances.entry(name).or_default();
                match keys.get(&Some(key.clone())) {
                    Some(existing) if *existing != instance => {
                        let first = origin[&at];
                        return InstanceConflictSnafu {
                            addr: at,
                            first,
                            second: &variant.name,
                        }
                        .fail();
                    }
                    Some(_) => {}
                    None => {
                        origin.insert(at, &variant.name);
                        keys.insert(Some(key), instance);
                    }
                }
            }
        }
        Ok(instances)
    }

    /// Every external kit, as a reference and as source addresses.
    fn external_kits(&self) -> (Vec<KitDep>, Vec<String>) {
        let kits: Vec<KitDep> = self
            .model
            .external_kits
            .iter()
            .map(|k| KitDep {
                vendor: k.vendor.clone(),
                name: k.name.clone(),
            })
            .collect();
        let addrs = kits.iter().map(|k| kit_addr(&k.vendor, &k.name)).collect();
        (kits, addrs)
    }

    fn local_kits(&self, names: impl IntoIterator<Item = String>) -> Vec<Named> {
        names
            .into_iter()
            .filter_map(|name| self.model.kits.get(&name))
            .map(|kit| Named {
                name: kit.name.clone(),
                addr: kit_addr(&kit.vendor, &kit.name),
            })
            .collect()
    }

    /// `names` with the address of the instance to use: for `variant`, each package's own
    /// [instance](Self::instance_key) for it; without one, the shared builds.
    fn package_refs(
        &self,
        names: impl IntoIterator<Item = String>,
        variant: Option<&crate::model::Variant>,
    ) -> Result<Vec<Named>> {
        names
            .into_iter()
            .map(|name| {
                let key = match variant {
                    Some(variant) => instance_key(self.model, &name, variant)?,
                    None => None,
                };
                Ok(Named {
                    addr: package_addr(&name, key.as_deref()),
                    name,
                })
            })
            .collect()
    }

    fn package(
        &mut self,
        name: &str,
        key: Option<&str>,
        depends: Vec<Named>,
        variant_scope: Option<wire::VariantScope>,
    ) -> Result<()> {
        let model = self.model;
        let pkg = &model.packages[name];
        let at = package_addr(name, key);

        let src = format!("{at}/src");
        self.sources.insert(
            addr(&src)?,
            element(
                &src,
                "local",
                None,
                None,
                BTreeMap::from([
                    ("path".to_string(), json!(model.path(&pkg.dir))),
                    ("out".to_string(), json!(".")),
                ]),
            )?,
        );

        let mut files = Vec::new();
        for (i, file) in pkg.external_files.iter().enumerate() {
            let file_addr = format!("{at}/files/{i}");
            let cfg = wire::LookasideConfig {
                file: file.clone(),
                lookaside: model.storage.lookaside.clone(),
            };
            self.sources.insert(
                addr(&file_addr)?,
                element(
                    &file_addr,
                    "lookaside",
                    None,
                    None,
                    config(&file_addr, &cfg)?,
                )?,
            );
            files.push(file_addr);
        }

        let bundles = self.bundles(name)?;

        let uses_sources = !pkg.source_groups.is_empty();
        let (external_kits, external_addrs) = self.external_kits();
        let rpm = RpmConfig {
            project: self.project(),
            package: pkg.clone(),
            variant_scope,
            depends,
            local_kits: self.local_kits(model.package_kits(pkg)),
            external_kits,
            vendored: (uses_sources && self.vendors_sources()).then(|| SOURCES_VENDOR.to_string()),
            go_vendored: (uses_sources && !self.go_modules().is_empty())
                .then(|| SOURCES_GO_VENDOR.to_string()),
            bundles,
        };
        let mut source_scopes = vec![
            ("package", vec![src]),
            ("files", files),
            ("kits", external_addrs),
            ("sdk", vec![sdk_addr(model)]),
        ];
        if uses_sources {
            source_scopes.push(("sources", vec![SOURCES.to_string()]));
        }
        self.transforms.insert(
            addr(&at)?,
            element(
                &at,
                "rpm",
                Some(&self.sdk_isolated),
                Some(scopes(source_scopes)?),
                config(&at, &rpm)?,
            )?,
        );
        Ok(())
    }

    /// Lowers a `bundle-modules` transform for each external file of package `name` that
    /// bundles modules, at `//packages/<p>/bundle/<file>`, and returns their addresses. Every
    /// instance of the package shares them: vendoring does not depend on the variant.
    fn bundles(&mut self, name: &str) -> Result<Vec<String>> {
        let pkg = &self.model.packages[name];
        let shared = package_addr(name, None);
        let mut bundles = Vec::new();
        for (i, file) in pkg.external_files.iter().enumerate() {
            if file.bundle_modules.as_ref().is_none_or(Vec::is_empty) {
                continue;
            }
            let file_name = buildsys::lookaside::external_file_name(file).context(BundleSnafu {
                package: name,
                url: &file.url,
            })?;
            let at = format!("{shared}/bundle/{}", file_name.display());
            let cfg = wire::BundleConfig {
                output: buildsys::inputs::bundle_output_path(file, &file_name),
                file: file.clone(),
                file_name,
            };
            self.transforms.insert(
                addr(&at)?,
                element(
                    &at,
                    "bundle-modules",
                    Some(&self.sdk_open),
                    Some(scopes(vec![("file", vec![format!("{shared}/files/{i}")])])?),
                    config(&at, &cfg)?,
                )?,
            );
            bundles.push(at);
        }
        Ok(bundles)
    }

    fn kit(&mut self, kit: &crate::model::Kit) -> Result<()> {
        let model = self.model;
        let at = kit_addr(&kit.vendor, &kit.name);
        let kit_deps = model.kit_closure(&kit.kits);
        // The kit ships its packages and what they require, except packages that a kit it
        // depends on already ships.
        let provided: std::collections::BTreeSet<String> = kit_deps
            .iter()
            .filter_map(|k| model.kits.get(k))
            .flat_map(|k| model.package_closure(&k.packages))
            .collect();
        let packages = model
            .package_closure(&kit.packages)
            .into_iter()
            .filter(|p| kit.packages.contains(p) || !provided.contains(p));
        let (external_kits, external_addrs) = self.external_kits();
        let cfg = KitConfig {
            project: self.project(),
            kit: kit.clone(),
            packages: self.package_refs(packages, None)?,
            local_kits: self.local_kits(kit_deps),
            external_kits,
        };
        self.transforms.insert(
            addr(&at)?,
            element(
                &at,
                "kit",
                Some(&self.sdk_isolated),
                Some(scopes(vec![
                    ("kits", external_addrs),
                    ("sdk", vec![sdk_addr(model)]),
                ])?),
                config(&at, &cfg)?,
            )?,
        );
        Ok(())
    }

    fn variant(&mut self, variant: &crate::model::Variant) -> Result<()> {
        let model = self.model;
        let packages = self.package_refs(
            model.package_closure(&variant.local_packages),
            Some(variant),
        )?;
        let repo_at = variant_repo_addr(&variant.name);
        let image_at = variant_addr(&variant.name);
        let (external_kits, external_addrs) = self.external_kits();
        let installed = variant
            .manifest
            .included_packages
            .iter()
            .flatten()
            .map(|name| {
                model
                    .packages
                    .get(name)
                    .map_or_else(|| name.clone(), |pkg| pkg.rpm_name.clone())
            })
            .collect();
        let cfg = VariantConfig {
            project: self.project(),
            variant: variant.clone(),
            packages,
            installed,
            local_kits: self.local_kits(model.kit_closure(&variant.kits)),
            external_kits,
            repo: repo_at.clone(),
            guests: variant
                .manifest
                .guest_images
                .iter()
                .flatten()
                .map(|(name, install_path)| wire::Guest {
                    name: name.clone(),
                    install_path: install_path.clone(),
                    addr: variant_addr(name),
                })
                .collect(),
        };
        // KMS signing reaches AWS, as twoliter's image stages do with `--network host`.
        let signing = &self.options.signing;
        let image_env = if signing.uses_kms(crate::transform::variant::image_signing(&cfg)) {
            &self.sdk_open
        } else {
            &self.sdk_isolated
        };
        let migrations_at = variant_migrations_addr(&variant.name);
        let kmodkit_at = variant_kmodkit_addr(&variant.name);
        let repack_at = variant_repack_addr(&variant.name);
        for (at, kind) in [
            (&repo_at, "variant-repo"),
            (&image_at, "variant-image"),
            (&migrations_at, "variant-migrations"),
            (&kmodkit_at, "variant-kmodkit"),
            (&repack_at, "variant-repack"),
        ] {
            let mut cfg = config(at, &cfg)?;
            let mut env = &self.sdk_isolated;
            let mut source_scopes = vec![
                ("kits", external_addrs.clone()),
                ("sdk", vec![sdk_addr(model)]),
            ];
            if kind == "variant-repack" {
                // Repacking re-signs, and twoliter's stage always has the network.
                cfg.insert(PROJECT_ROOT.to_string(), json!(model.root));
                cfg.insert(
                    crate::secrets::SIGNING.to_string(),
                    serde_json::to_value(signing).context(ConfigSnafu { addr: at.as_str() })?,
                );
                env = &self.sdk_open;
                source_scopes = vec![("sdk", vec![sdk_addr(model)])];
                if let Some(dir) = self.options.repack_inputs.get(&variant.name) {
                    let input = format!("{at}/input");
                    self.sources.insert(
                        addr(&input)?,
                        element(
                            &input,
                            "local",
                            None,
                            None,
                            BTreeMap::from([
                                ("path".to_string(), json!(dir)),
                                ("out".to_string(), json!(".")),
                            ]),
                        )?,
                    );
                    source_scopes
                        .push((crate::transform::variant::repack::IMAGES_SCOPE, vec![input]));
                }
            }
            if kind == "variant-image" {
                cfg.insert(PROJECT_ROOT.to_string(), json!(model.root));
                cfg.insert(
                    crate::secrets::SIGNING.to_string(),
                    serde_json::to_value(signing).context(ConfigSnafu { addr: at.as_str() })?,
                );
                env = image_env;
            }
            self.transforms.insert(
                addr(at)?,
                element(at, kind, Some(env), Some(scopes(source_scopes)?), cfg)?,
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::model::validate::test::{model, package};
    use crate::model::*;

    fn keys<T>(map: &BTreeMap<Addr, T>) -> Vec<String> {
        map.keys().map(|a| a.to_string()).collect()
    }

    #[test]
    fn emits_address_table() {
        let mut m = model();
        m.external_kits.push(ImageRef {
            name: "core-kit".into(),
            vendor: "bottlerocket".into(),
            version: "=1.0.0".parse().unwrap(),
        });
        m.packages.insert("b".into(), package("b", &["a"]));
        m.kits.insert(
            "my-kit".into(),
            Kit {
                name: "my-kit".into(),
                vendor: "bottlerocket".into(),
                dir: "kits/my-kit".into(),
                packages: ["b".to_string()].into(),
                kits: Default::default(),
            },
        );
        let schema = to_edo(&m).unwrap();
        assert_eq!(
            keys(schema.vendors()),
            ["//vendor/bottlerocket", "//vendor/bottlerocket-sdk"]
        );
        assert_eq!(
            keys(schema.requires()),
            ["//bottlerocket-sdk", "//kits/bottlerocket/core-kit"]
        );
        // The environments are keyed by the locked SDK digest.
        assert_eq!(
            keys(schema.environments()),
            ["//sdk-isolated/00", "//sdk-open/00"]
        );
        assert_eq!(
            schema.transforms()[&Addr::parse("//packages/a").unwrap()]
                .environment
                .as_ref()
                .unwrap()
                .to_string(),
            "//sdk-isolated/00"
        );
        assert_eq!(
            keys(schema.transforms()),
            ["//kits/bottlerocket/my-kit", "//packages/a", "//packages/b"]
        );
        let b = &schema.transforms()[&Addr::parse("//packages/b").unwrap()];
        assert_eq!(b.kind, "rpm");
        assert_eq!(b.config["depends"][0]["addr"], "//packages/a");
        assert_eq!(
            b.config["external-kits"][0],
            json!({"vendor": "bottlerocket", "name": "core-kit"})
        );
        assert!(schema.get_config().contains_key("container"));
        // The kit ships its packages and their dependencies.
        let kit = &schema.transforms()[&Addr::parse("//kits/bottlerocket/my-kit").unwrap()];
        let shipped: Vec<&str> = kit.config["packages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["name"].as_str().unwrap())
            .collect();
        assert_eq!(shipped, ["a", "b"]);
    }

    #[test]
    fn variant_sensitive_packages_get_keyed_instances() {
        let mut m = model();
        let mut sensitive = package("s", &[]);
        sensitive.variant_sensitive = Some(buildsys::manifest::VariantSensitivity::Specific(
            buildsys::manifest::SensitivityType::Platform,
        ));
        m.packages.insert("s".into(), sensitive);
        m.packages.insert("a".into(), package("a", &["s"]));
        for name in ["aws-dev", "metal-dev"] {
            m.variants.insert(
                name.into(),
                Variant {
                    name: name.into(),
                    dir: format!("variants/{name}").into(),
                    manifest: Default::default(),
                    local_packages: ["a".to_string()].into(),
                    kits: Default::default(),
                },
            );
        }
        let schema = to_edo(&m).unwrap();
        assert_eq!(
            keys(schema.transforms()),
            [
                "//packages/a",
                "//packages/s",
                "//packages/s@aws",
                "//packages/s@metal",
                "//variants/aws-dev",
                "//variants/aws-dev/kmodkit",
                "//variants/aws-dev/migrations",
                "//variants/aws-dev/repack",
                "//variants/aws-dev/repo",
                "//variants/metal-dev",
                "//variants/metal-dev/kmodkit",
                "//variants/metal-dev/migrations",
                "//variants/metal-dev/repack",
                "//variants/metal-dev/repo",
            ]
        );
        let repo = &schema.transforms()[&Addr::parse("//variants/metal-dev/repo").unwrap()];
        let addrs: Vec<&str> = repo.config["packages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["addr"].as_str().unwrap())
            .collect();
        assert_eq!(addrs, ["//packages/a", "//packages/s@metal"]);
        let image = &schema.transforms()[&Addr::parse("//variants/metal-dev").unwrap()];
        assert_eq!(image.config[PROJECT_ROOT], "/project");
        assert!(!repo.config.contains_key(PROJECT_ROOT));
        // The non-sensitive dependent builds against the shared build, which exists.
        let a = &schema.transforms()[&Addr::parse("//packages/a").unwrap()];
        assert_eq!(a.config["depends"][0]["addr"], "//packages/s");
        // Each keyed instance gets its platform's macro and bcond; the shared build none.
        let scope = |at: &str| -> Option<wire::VariantScope> {
            let rpm: RpmConfig = schema.transforms()[&Addr::parse(at).unwrap()]
                .get()
                .unwrap();
            rpm.variant_scope
        };
        assert_eq!(scope("//packages/s"), None);
        let aws = scope("//packages/s@aws").unwrap();
        assert_eq!(aws.key, "aws");
        assert_eq!(aws.macros, "%_cross_variant_platform aws\n");
        assert_eq!(aws.bconds, "%bcond_without aws_platform\n");
        let metal = scope("//packages/s@metal").unwrap();
        assert_eq!(metal.bconds, "%bcond_without metal_platform\n");
    }

    fn sensitive(
        name: &str,
        depends: &[&str],
        sensitivity: buildsys::manifest::SensitivityType,
    ) -> Package {
        let mut pkg = package(name, depends);
        pkg.variant_sensitive = Some(buildsys::manifest::VariantSensitivity::Specific(
            sensitivity,
        ));
        pkg
    }

    fn variant(name: &str, packages: &[&str]) -> Variant {
        Variant {
            name: name.into(),
            dir: format!("variants/{name}").into(),
            manifest: Default::default(),
            local_packages: packages.iter().map(|p| p.to_string()).collect(),
            kits: Default::default(),
        }
    }

    fn depends_of(schema: &Schema, at: &str) -> Vec<String> {
        schema.transforms()[&Addr::parse(at).unwrap()].config["depends"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| d["addr"].as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn dependencies_are_keyed_by_their_own_sensitivity() {
        let mut m = model();
        use buildsys::manifest::SensitivityType::{Family, Platform};
        m.packages.insert("f".into(), sensitive("f", &[], Family));
        m.packages
            .insert("p".into(), sensitive("p", &["f", "n"], Platform));
        let mut never = package("n", &[]);
        never.variant_sensitive = Some(buildsys::manifest::VariantSensitivity::Any(false));
        m.packages.insert("n".into(), never);
        m.variants
            .insert("aws-dev".into(), variant("aws-dev", &["p"]));
        let schema = to_edo(&m).unwrap();
        assert_eq!(
            depends_of(&schema, "//packages/p@aws+aws-dev"),
            ["//packages/f@aws-dev", "//packages/n"]
        );
        let repo = &schema.transforms()[&Addr::parse("//variants/aws-dev/repo").unwrap()];
        let addrs: Vec<&str> = repo.config["packages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["addr"].as_str().unwrap())
            .collect();
        assert_eq!(
            addrs,
            [
                "//packages/f@aws-dev",
                "//packages/n",
                "//packages/p@aws+aws-dev"
            ]
        );
        // Every referenced address is built.
        for element in schema.transforms().values() {
            for dep in element
                .config
                .get("depends")
                .and_then(|d| d.as_array())
                .into_iter()
                .flatten()
            {
                let dep = Addr::parse(dep["addr"].as_str().unwrap()).unwrap();
                assert!(schema.transforms().contains_key(&dep), "{dep} is not built");
            }
        }
    }

    #[test]
    fn variants_install_included_packages_by_rpm_name() {
        let mut m = model();
        m.packages.get_mut("a").unwrap().rpm_name = "a-rpm".into();
        m.packages.insert("b".into(), package("b", &[]));
        let mut v = variant("aws-dev", &["a", "b"]);
        v.manifest.included_packages = Some(vec!["a".into(), "release".into()]);
        m.variants.insert(v.name.clone(), v);
        let schema = to_edo(&m).unwrap();
        let repo = &schema.transforms()[&Addr::parse("//variants/aws-dev/repo").unwrap()];
        assert_eq!(repo.config["installed"], json!(["a-rpm", "release"]));
    }

    #[test]
    fn same_sensitivity_dependencies_share_the_key() {
        let mut m = model();
        use buildsys::manifest::SensitivityType::Platform;
        m.packages.insert("s".into(), sensitive("s", &[], Platform));
        m.packages
            .insert("p".into(), sensitive("p", &["s"], Platform));
        for name in ["aws-dev", "aws-k8s-1.31"] {
            m.variants.insert(name.into(), variant(name, &["p"]));
        }
        let schema = to_edo(&m).unwrap();
        assert_eq!(
            depends_of(&schema, "//packages/p@aws"),
            ["//packages/s@aws"]
        );
        assert_eq!(depends_of(&schema, "//packages/p"), ["//packages/s"]);
    }

    #[test]
    fn pins_replace_requirements() {
        let mut m = model();
        m.overrides.sdk_override = Some(ImagePin {
            name: "bottlerocket-sdk".into(),
            vendor: "bottlerocket".into(),
            version: "0.83.0".parse().unwrap(),
            digest: Some("sha256:abc".into()),
            local_path: None,
        });
        m.overrides.vendor.insert(
            "bottlerocket".into(),
            Vendor {
                registry: "example.com/mirror".into(),
            },
        );
        let schema = to_edo(&m).unwrap();
        assert!(schema.requires().is_empty());
        assert_eq!(
            keys(schema.environments()),
            ["//sdk-isolated/abc", "//sdk-open/abc"]
        );
        // Kit vendors leave pinned images out of kit dependencies.
        let kit_vendor = &schema.vendors()[&Addr::parse("//vendor/bottlerocket").unwrap()];
        assert_eq!(
            kit_vendor.config["pinned"],
            json!({"bottlerocket-sdk": "0.83.0"})
        );
        let sdk = &schema.sources()[&Addr::parse("//bottlerocket-sdk").unwrap()];
        assert_eq!(
            sdk.config["uri"],
            "example.com/mirror/bottlerocket-sdk:v0.83.0"
        );
        assert_eq!(sdk.config["ref"], "abc");
        let vendor = &schema.vendors()[&Addr::parse("//vendor/bottlerocket").unwrap()];
        assert_eq!(vendor.config["uri"], "example.com/mirror");
    }

    #[test]
    fn local_kit_pins_use_the_kit_image_source() {
        let mut m = model();
        m.external_kits.push(ImageRef {
            name: "core-kit".into(),
            vendor: "bottlerocket".into(),
            version: "=1.0.0".parse().unwrap(),
        });
        m.overrides.kit_override.push(ImagePin {
            name: "core-kit".into(),
            vendor: "bottlerocket".into(),
            version: "1.0.0".parse().unwrap(),
            digest: None,
            local_path: Some("/pins/core-kit.tar".into()),
        });
        let schema = to_edo(&m).unwrap();
        let kit = &schema.sources()[&Addr::parse("//kits/bottlerocket/core-kit").unwrap()];
        assert_eq!(kit.kind, "kit-image");
        assert_eq!(kit.config["path"], "/pins/core-kit.tar");
    }

    #[test]
    fn s3_lookaside_emits_source_cache() {
        let mut m = model();
        m.storage.lookaside = Some(Lookaside::S3 {
            bucket: "b".into(),
            prefix: None,
        });
        let schema = to_edo(&m).unwrap();
        assert_eq!(schema.get_source_caches()["lookaside"].kind, "s3");
    }

    #[test]
    fn bundled_files_get_a_bundle_transform() {
        let mut m = model();
        let name = m.packages.keys().next().unwrap().clone();
        m.packages.get_mut(&name).unwrap().external_files = vec![
            buildsys::manifest::ExternalFile {
                path: None,
                sha512: "a".repeat(128),
                url: "https://example.com/plain-1.0.tar.gz".into(),
                force_upstream: None,
                bundle_modules: None,
                bundle_root_path: None,
                bundle_output_path: None,
            },
            buildsys::manifest::ExternalFile {
                path: None,
                sha512: "b".repeat(128),
                url: "https://example.com/mod-1.0.tar.gz".into(),
                force_upstream: None,
                bundle_modules: Some(vec![buildsys::manifest::BundleModule::Go]),
                bundle_root_path: None,
                bundle_output_path: None,
            },
        ];
        let schema = to_edo(&m).unwrap();
        let at = format!("//packages/{name}/bundle/mod-1.0.tar.gz");
        let bundle = &schema.transforms()[&addr(&at).unwrap()];
        assert_eq!(bundle.kind, "bundle-modules");
        let (_, open) = environment_addrs(&m);
        assert_eq!(bundle.environment.as_ref().unwrap().to_string(), open);
        let cfg: wire::BundleConfig = bundle.get().unwrap();
        assert_eq!(
            cfg.output,
            std::path::PathBuf::from("bundled-mod-1.0.tar.gz")
        );
        let rpm: wire::RpmConfig = schema.transforms()[&addr(&package_addr(&name, None)).unwrap()]
            .get()
            .unwrap();
        assert_eq!(rpm.bundles, vec![at]);
    }

    /// Image builds that sign with KMS reach AWS, so they run in the open environment, and the
    /// signing config rides outside the wire config.
    #[test]
    fn kms_signing_opens_the_image_environment() {
        let mut m = model();
        m.variants.insert(
            "aws-dev".into(),
            Variant {
                name: "aws-dev".into(),
                dir: "variants/aws-dev".into(),
                manifest: Default::default(),
                local_packages: Default::default(),
                kits: Default::default(),
            },
        );
        let tmp = tempfile::tempdir().unwrap();
        let mut options = Options::new(&m, &Default::default());
        options.signing.sbkeys_dir = tmp.path().to_path_buf();
        options.signing.infra_config = tmp.path().join("Infra.toml");
        let env = |options: &Options| {
            let schema = to_edo_with(&m, options).unwrap();
            let image = &schema.transforms()[&Addr::parse("//variants/aws-dev").unwrap()];
            let wire: wire::VariantConfig = image.get().unwrap();
            assert_eq!(wire.variant.name, "aws-dev");
            assert!(image.config.contains_key(crate::secrets::SIGNING));
            let repo = &schema.transforms()[&Addr::parse("//variants/aws-dev/repo").unwrap()];
            assert!(
                repo.environment
                    .as_ref()
                    .unwrap()
                    .to_string()
                    .starts_with(SDK_ISOLATED)
            );
            image.environment.as_ref().unwrap().to_string()
        };
        assert!(env(&options).starts_with(SDK_ISOLATED));
        std::fs::write(tmp.path().join("kms-sign.json"), "{}").unwrap();
        assert!(env(&options).starts_with(SDK_OPEN));
    }

    /// Repacking depends on the built images, or takes a host directory as a `local` source.
    #[test]
    fn repack_input_is_the_build_or_a_host_dir() {
        let mut m = model();
        m.variants.insert(
            "aws-dev".into(),
            Variant {
                name: "aws-dev".into(),
                dir: "variants/aws-dev".into(),
                manifest: Default::default(),
                local_packages: Default::default(),
                kits: Default::default(),
            },
        );
        let at = Addr::parse("//variants/aws-dev/repack").unwrap();
        let mut options = Options::new(&m, &Default::default());
        let schema = to_edo_with(&m, &options).unwrap();
        let repack = &schema.transforms()[&at];
        assert_eq!(repack.kind, "variant-repack");
        assert!(
            repack
                .environment
                .as_ref()
                .unwrap()
                .to_string()
                .starts_with(SDK_OPEN)
        );
        assert!(
            !schema
                .sources()
                .keys()
                .any(|a| a.to_string().contains("repack"))
        );

        options
            .repack_inputs
            .insert("aws-dev".into(), "/images/aws-dev".into());
        let schema = to_edo_with(&m, &options).unwrap();
        let input = &schema.sources()[&Addr::parse("//variants/aws-dev/repack/input").unwrap()];
        assert_eq!(input.kind, "local");
        assert_eq!(input.config["path"], "/images/aws-dev");
        let SourceMap::Unresolved(scopes) = schema.transforms()[&at].source.as_ref().unwrap()
        else {
            panic!("lowering leaves sources unresolved");
        };
        assert_eq!(
            scopes[crate::transform::variant::repack::IMAGES_SCOPE][0].to_string(),
            "//variants/aws-dev/repack/input"
        );
    }
}
