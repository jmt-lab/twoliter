//! The edo transforms pint registers (docs/pint/08).
//!
//! Each transform stages the `build-scripts` it runs into `bin/` and satisfies the contract in the
//! script's header. Its unique-id covers the model fields it reads (its element config), the ids
//! of its dependencies and sources, the fingerprint of the scripts it stages,
//! `TOOLS_FINGERPRINT` when it needs the multicall tools, and the target arch.
//!
//! Inside the container, the environment's workspace is root's home, `/root`, which also serves
//! as the builder's home that the scripts expect as their working directory.

pub mod bundle;
#[cfg(test)]
mod contract;
pub mod kit;
pub mod rpm;
pub mod sdk_task;
pub mod variant;

use build_scripts::Script;
use buildsys::manifest::SupportedArch;
use edo::context::{Addr, Context, Element, Handle, Log};
use edo::environment::Environment;
use edo::source::Source;
use edo::storage::{
    Artifact, ArtifactStageOptions, Compression, Config, Digest, DigestBuilder, Id, LayerOptions,
    MediaType,
};
use edo::transform::{TransformError, TransformStatus};
use serde::Serialize;
use snafu::{ResultExt, Snafu, ensure};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::str::FromStr;

/// Where the scripts a transform runs are staged, relative to the workspace.
pub const BIN: &str = "bin";

/// The workspace path that steps are computed for when hashing them into unique-ids.
pub(crate) const ID_HOME: &str = "/root";

/// `ctx.args()` keys, set from the command line.
pub const ARG_ARCH: &str = "arch";
pub const ARG_BUILD_ID: &str = "build-id";
pub const ARG_BUILD_ID_TIMESTAMP: &str = "build-id-timestamp";

const DEFAULT_BUILD_ID: &str = "00000000";
const DEFAULT_BUILD_ID_TIMESTAMP: &str = "0";

#[derive(Debug, Snafu)]
#[snafu(visibility(pub(crate)))]
pub enum Error {
    #[snafu(display("unsupported target arch '{arch}'"))]
    Arch { arch: String },

    #[snafu(display("invalid configuration for {addr}: {source}"))]
    Config {
        addr: Addr,
        source: Box<edo::context::ContextError>,
    },

    #[snafu(display("invalid address '{addr}': {source}"))]
    Address {
        addr: String,
        source: Box<edo::context::ContextError>,
    },

    #[snafu(display("failed to add source for {addr}: {source}"))]
    AddSource {
        addr: Addr,
        source: Box<edo::context::ContextError>,
    },

    #[snafu(display("{addr} depends on {depend}, which is not a transform"))]
    Depend { addr: Addr, depend: Addr },

    #[snafu(display("failed to run `{command}` while staging {addr}"))]
    Stage { addr: Addr, command: String },

    #[snafu(display("failed to serialize data for {addr}: {source}"))]
    Serialize {
        addr: Addr,
        source: serde_json::Error,
    },

    #[snafu(display("kit source {addr} does not have the form //kits/<vendor>/<name>"))]
    KitAddr { addr: Addr },

    #[snafu(display("failed to read {}: {source}", path.display()))]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },

    #[snafu(display("{addr}: {message}"))]
    Invalid { addr: Addr, message: String },

    #[snafu(transparent)]
    Tools { source: crate::tools::stage::Error },

    #[snafu(transparent)]
    Secrets { source: crate::secrets::Error },
}

impl From<Error> for TransformError {
    fn from(value: Error) -> Self {
        Self::Implementation {
            source: Box::new(value),
        }
    }
}

impl From<Error> for edo::context::ContextError {
    fn from(value: Error) -> Self {
        Self::Component {
            source: Box::new(value),
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;

pub(crate) fn addr(s: &str) -> Result<Addr> {
    Addr::parse(s)
        .map_err(Box::new)
        .context(AddressSnafu { addr: s })
}

/// Deserializes the element's config.
pub(crate) fn config<T: serde::de::DeserializeOwned>(element: &Element) -> Result<T> {
    element.get().map_err(Box::new).context(ConfigSnafu {
        addr: element.addr.clone(),
    })
}

/// The target arch: the `arch` argument, else the host's.
pub(crate) fn target_arch(args: &HashMap<String, String>) -> Result<SupportedArch> {
    let arch = args
        .get(ARG_ARCH)
        .cloned()
        .unwrap_or_else(|| std::env::consts::ARCH.to_string());
    let arch = match arch.as_str() {
        "amd64" => "x86_64",
        "arm64" => "aarch64",
        other => other,
    };
    SupportedArch::from_str(arch).map_err(|_| Error::Arch {
        arch: arch.to_string(),
    })
}

/// The build id and its Unix-seconds timestamp, which go into RPM release fields and image
/// names. The CLI sets them from the latest commit.
pub(crate) fn build_id(args: &HashMap<String, String>) -> (String, String) {
    (
        args.get(ARG_BUILD_ID)
            .cloned()
            .unwrap_or_else(|| DEFAULT_BUILD_ID.to_string()),
        args.get(ARG_BUILD_ID_TIMESTAMP)
            .cloned()
            .unwrap_or_else(|| DEFAULT_BUILD_ID_TIMESTAMP.to_string()),
    )
}

/// The OCI platform architecture of `arch`.
pub(crate) fn oci_arch(arch: SupportedArch) -> &'static str {
    arch.goarch()
}

/// A source resolved from one of the element's source scopes, with its address.
pub(crate) struct ScopedSource {
    pub addr: Addr,
    pub source: Source,
}

/// Registers the sources in `scope` of the element. Kit images are scoped to `arch`.
pub(crate) async fn scope_sources(
    element: &Element,
    ctx: &Context,
    scope: &str,
    arch: SupportedArch,
) -> Result<Vec<ScopedSource>> {
    let Some(elements) = element
        .source
        .as_ref()
        .and_then(|s| s.get_resolved())
        .and_then(|scopes| scopes.get(scope))
    else {
        return Ok(Vec::new());
    };
    let mut sources = Vec::new();
    for el in elements {
        let mut scoped = el.clone();
        if scoped.kind == "kit-image" && !scoped.config.contains_key("platform") {
            let platform =
                crate::source::kit_image::twoliter_arch_to_oci_platform(&arch.to_string());
            scoped.config.insert(
                "platform".to_string(),
                serde_json::to_value(platform).context(SerializeSnafu {
                    addr: el.addr.clone(),
                })?,
            );
        }
        let source = ctx
            .add_source(&scoped)
            .await
            .map_err(Box::new)
            .context(AddSourceSnafu {
                addr: el.addr.clone(),
            })?;
        sources.push(ScopedSource {
            addr: el.addr.clone(),
            source,
        });
    }
    Ok(sources)
}

/// Splits a `//kits/<vendor>/<name>` address.
pub(crate) fn kit_vendor_name(addr: &Addr) -> Result<(String, String)> {
    let id = addr.to_id();
    let parts: Vec<&str> = id.split('/').collect();
    let safe = |s: &str| !s.is_empty() && s != "." && s != ".." && !s.contains('\0');
    match parts.as_slice() {
        ["kits", vendor, name] if safe(vendor) && safe(name) => {
            Ok((vendor.to_string(), name.to_string()))
        }
        _ => KitAddrSnafu { addr: addr.clone() }.fail(),
    }
}

/// Builds a transform's unique-id.
pub(crate) struct UniqueId {
    hash: DigestBuilder,
}

impl UniqueId {
    /// Starts with `config`, the model fields the transform reads, serialized canonically:
    /// every map in the model is ordered.
    pub fn new(addr: &Addr, config: &impl Serialize) -> Result<Self> {
        let bytes = serde_json::to_vec(config).context(SerializeSnafu { addr: addr.clone() })?;
        let mut hash = Digest::builder();
        hash.update(b"config\0");
        hash.update(&bytes);
        Ok(Self { hash })
    }

    pub fn id(&mut self, id: &Id) -> &mut Self {
        self.hash.update(b"\0id\0");
        self.hash.update(id.digest().hash());
        self
    }

    /// The scripts the transform stages.
    pub fn scripts(&mut self, scripts: &[Script]) -> &mut Self {
        for script in scripts {
            self.hash.update(b"\0script\0");
            self.hash.update(script.name.as_bytes());
            self.hash
                .update(format!("\0{:o}\0", script.mode).as_bytes());
            self.hash.update(script.sha256().as_bytes());
        }
        self
    }

    /// How the scripts are run: each step's script, arguments, directory, and user. `steps` is
    /// computed for a fixed workspace path, so it does not depend on the environment.
    pub fn steps(&mut self, steps: &[Step]) -> &mut Self {
        for step in steps {
            self.hash.update(b"\0step\0");
            self.hash.update(step.script.name.as_bytes());
            self.hash
                .update(format!("\0{}\0{}\0", step.dir, step.root).as_bytes());
            for arg in &step.args {
                self.hash.update(arg.as_bytes());
                self.hash.update(b"\0");
            }
        }
        self
    }

    /// The multicall tools, for transforms that stage them.
    pub fn tools(&mut self) -> &mut Self {
        self.hash.update(b"\0tools\0");
        self.hash.update(crate::TOOLS_FINGERPRINT.as_bytes());
        self
    }

    /// The identities of the secrets the transform declares, never their values.
    pub fn secrets(&mut self, identities: &[String]) -> &mut Self {
        for identity in identities {
            self.bytes("secret", identity);
        }
        self
    }

    pub fn bytes(&mut self, label: &str, value: impl AsRef<[u8]>) -> &mut Self {
        self.hash.update(b"\0");
        self.hash.update(label.as_bytes());
        self.hash.update(b"\0");
        self.hash.update(value.as_ref());
        self
    }

    pub fn build(&self, name: impl Into<String>, arch: SupportedArch) -> Id {
        Id::builder()
            .name(name.into())
            .digest(self.hash.build())
            .arch(arch.to_string())
            .build()
    }
}

/// The ids of the transforms at `addrs`.
pub(crate) async fn transform_ids(ctx: &Handle, from: &Addr, addrs: &[Addr]) -> Result<Vec<Id>> {
    let mut ids = Vec::new();
    for depend in addrs {
        ensure!(
            ctx.get(depend).is_some(),
            DependSnafu {
                addr: from.clone(),
                depend: depend.clone(),
            }
        );
        ids.push(ctx.unique_id_of(depend).await.map_err(|e| Error::Invalid {
            addr: depend.clone(),
            message: e.to_string(),
        })?);
    }
    Ok(ids)
}

/// Writes `scripts` into `dir` with their modes.
pub(crate) async fn stage_scripts(
    log: &Log,
    id: &Id,
    env: &Environment,
    from: &Addr,
    dir: &Path,
    scripts: &[Script],
) -> std::result::Result<(), TransformError> {
    env.create_dir(dir).await?;
    for script in scripts {
        let path = dir.join(script.name);
        if let Some(parent) = path.parent() {
            env.create_dir(parent).await?;
        }
        env.write_bytes(&path, script.body.as_bytes()).await?;
        let command = format!("chmod {:o} {}", script.mode, script.name);
        ensure!(
            env.execute(log, id, dir, &command).await?,
            StageSnafu {
                addr: from.clone(),
                command,
            }
        );
    }
    Ok(())
}

/// Stages the symlinks through which the scripts reach the secrets in `secrets`, which edo
/// mounts outside the workspace.
pub(crate) async fn stage_secret_links(
    log: &Log,
    id: &Id,
    env: &Environment,
    from: &Addr,
    secrets: &crate::secrets::SecretSet,
) -> std::result::Result<(), TransformError> {
    for (link, target) in secrets.links() {
        if let Some(parent) = link.parent().filter(|p| !p.as_os_str().is_empty()) {
            env.create_dir(parent).await?;
        }
        let command = format!(
            "ln -sfn {} {}",
            edo::environment::shell_quote_path(&target),
            edo::environment::shell_quote_path(&link)
        );
        ensure!(
            env.execute(log, id, Path::new("."), &command).await?,
            StageSnafu {
                addr: from.clone(),
                command,
            }
        );
    }
    Ok(())
}

/// Stages the artifact `id` into `path`, extracting archives.
pub(crate) async fn stage_id(
    ctx: &Handle,
    env: &Environment,
    id: Id,
    path: &Path,
) -> std::result::Result<(), TransformError> {
    env.create_dir(path).await?;
    env.stage(
        ctx,
        ArtifactStageOptions::builder().id(id).path(path).build(),
    )
    .await?;
    Ok(())
}

/// Stages the artifact `id` into `path` as files, without extracting or decompressing.
pub(crate) async fn stage_file(
    ctx: &Handle,
    env: &Environment,
    id: Id,
    path: &Path,
) -> std::result::Result<(), TransformError> {
    env.create_dir(path).await?;
    env.stage(
        ctx,
        ArtifactStageOptions::builder()
            .id(id)
            .path(path)
            .extract(false)
            .decompress(false)
            .build(),
    )
    .await?;
    Ok(())
}

/// Saves `dir` (relative to the workspace) as a single uncompressed tar layer.
pub(crate) async fn save_dir(
    ctx: &Handle,
    env: &Environment,
    id: &Id,
    dir: &Path,
    arch: SupportedArch,
    metadata: Option<serde_json::Value>,
) -> std::result::Result<Artifact, TransformError> {
    let writer = ctx.storage().safe_start_layer().await?;
    env.read_stream(dir, writer.clone()).await?;
    let layer = ctx
        .storage()
        .safe_finish_layer(
            &writer,
            &LayerOptions::builder()
                .media_type(MediaType::Tar(Compression::None))
                .platform(
                    ocilot::models::Platform::builder()
                        .os("linux")
                        .architecture(oci_arch(arch))
                        .build(),
                )
                .build(),
        )
        .await?;
    let config = Config::builder()
        .id(id.clone())
        .maybe_metadata(metadata)
        .build();
    let artifact = Artifact::builder()
        .config(config)
        .media_type(MediaType::Manifest)
        .layers(vec![layer])
        .build();
    ctx.storage().safe_save(&artifact).await?;
    Ok(artifact)
}

/// Maps a transform body's result onto a status.
pub(crate) fn status(
    log: &Log,
    result: std::result::Result<Artifact, TransformError>,
) -> TransformStatus {
    match result {
        Ok(artifact) => TransformStatus::Success(artifact),
        Err(e) => TransformStatus::Failed(Some(log.path()), e),
    }
}

/// Shell-quotes each word and joins them.
pub(crate) fn sh_words<I, S>(words: I) -> String
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    words
        .into_iter()
        .map(|w| edo::environment::shell_quote(w.as_ref()))
        .collect::<Vec<_>>()
        .join(" ")
}

/// One script run: the script (staged in [`BIN`]), its arguments, the directory it runs in, and
/// whether it runs as root.
#[derive(Debug, Clone)]
pub(crate) struct Step {
    pub script: Script,
    pub args: Vec<String>,
    /// Relative to the workspace. Steps that run as the builder use it as `$HOME`, as the
    /// builder's home is their working directory in `build.Dockerfile`.
    pub dir: &'static str,
    pub root: bool,
}

impl Step {
    /// A step run as root from the workspace, which is root's home.
    pub fn root(script: Script, args: Vec<String>) -> Self {
        Self {
            script,
            args,
            dir: ".",
            root: true,
        }
    }

    /// A step run as the builder from `dir`.
    pub fn builder(script: Script, args: Vec<String>, dir: &'static str) -> Self {
        Self {
            script,
            args,
            dir,
            root: false,
        }
    }
}

/// Runs `step` with `vars` exported. `home` is the workspace.
pub(crate) async fn run_step(
    log: &Log,
    id: &Id,
    env: &Environment,
    from: &Addr,
    home: &Path,
    step: &Step,
    vars: &BTreeMap<String, String>,
) -> std::result::Result<(), TransformError> {
    let mut vars = vars.clone();
    if !step.root {
        vars.insert("HOME".into(), home.join(step.dir).display().to_string());
    }
    let exports: Vec<String> = vars
        .iter()
        .map(|(k, v)| format!("{k}={}", edo::environment::shell_quote(v)))
        .collect();
    let command = format!(
        "env {} {} {}",
        exports.join(" "),
        edo::environment::shell_quote_path(&home.join(BIN).join(step.script.name)),
        sh_words(&step.args)
    );
    let dir = Path::new(step.dir);
    let ok = if step.root {
        env.execute_privileged(log, id, dir, &command).await?
    } else {
        env.execute(log, id, dir, &command).await?
    };
    ensure!(
        ok,
        StageSnafu {
            addr: from.clone(),
            command: step.script.name.to_string(),
        }
    );
    Ok(())
}

/// The env variables that tell `rpm-local-repo` which kits and packages to use.
pub(crate) fn repo_vars(
    arch: SupportedArch,
    packages: &[String],
    local_kits: &[String],
    external_kits: &[(String, String)],
) -> BTreeMap<String, String> {
    BTreeMap::from([
        ("ARCH".to_string(), arch.to_string()),
        ("PACKAGE_DEPENDENCIES".to_string(), packages.join(" ")),
        ("KIT_DEPENDENCIES".to_string(), local_kits.join(" ")),
        (
            "EXTERNAL_KIT_DEPENDENCIES".to_string(),
            external_kits
                .iter()
                .map(|(vendor, name)| format!("{vendor}/{name}"))
                .collect::<Vec<_>>()
                .join(" "),
        ),
    ])
}

/// Fetches every source that is not cached yet.
pub(crate) async fn cache_sources(
    sources: &[&ScopedSource],
    log: &Log,
    ctx: &Handle,
) -> std::result::Result<(), TransformError> {
    for s in sources {
        s.source.cache_in(log, ctx).await?;
    }
    Ok(())
}

/// Whether any source still needs fetching.
pub(crate) async fn needs_fetch(
    sources: &[&ScopedSource],
    ctx: &Handle,
) -> std::result::Result<bool, TransformError> {
    for s in sources {
        if !s.source.is_cached(ctx).await? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The addresses of `names`.
pub(crate) fn addrs(names: &[crate::lower::wire::Named]) -> Result<Vec<Addr>> {
    names.iter().map(|n| addr(&n.addr)).collect()
}

/// Stages each external kit at `<dir>/<vendor>/<name>/<arch>/` and writes
/// `<dir>/external-kit-metadata.json`, in the layout `rpm-local-repo` and `imghelper` expect.
pub(crate) async fn stage_external_kits(
    ctx: &Handle,
    env: &Environment,
    kits: &[ScopedSource],
    project: &crate::lower::wire::ProjectInfo,
    sdk: Option<&ScopedSource>,
    dir: &Path,
    arch: SupportedArch,
) -> std::result::Result<(), TransformError> {
    env.create_dir(dir).await?;
    let mut entries = Vec::new();
    for kit in kits {
        let (vendor, name) = kit_vendor_name(&kit.addr)?;
        let id = kit.source.cached_unique_id(ctx).await?;
        let artifact = ctx.storage().safe_open(&id).await?;
        let version = artifact
            .config()
            .metadata()
            .get("version")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        let source = artifact
            .config()
            .provides()
            .iter()
            .next()
            .cloned()
            .unwrap_or_default();
        entries.push(serde_json::json!({
            "name": name,
            "vendor": vendor,
            "version": version,
            "source": source,
            "digest": id.digest().to_string(),
        }));
        stage_id(
            ctx,
            env,
            id,
            &dir.join(&vendor).join(&name).join(arch.to_string()),
        )
        .await?;
    }
    let sdk_entry = match sdk {
        Some(sdk) => {
            let id = sdk.source.cached_unique_id(ctx).await?;
            let artifact = ctx.storage().safe_open(&id).await?;
            let source = artifact
                .config()
                .provides()
                .iter()
                .next()
                .cloned()
                .unwrap_or_default();
            sdk_metadata(project, &source, &id)
        }
        None => serde_json::json!({
            "name": project.sdk.name,
            "vendor": project.sdk.vendor,
            "version": "",
        }),
    };
    let doc = serde_json::json!({
        "sdk": sdk_entry,
        "kit": entries,
        "project_vendor": project.project_vendor,
    });
    env.write_bytes(
        &dir.join("external-kit-metadata.json"),
        serde_json::to_string(&doc)
            .map_err(|source| Error::Serialize {
                addr: Addr::default(),
                source,
            })?
            .as_bytes(),
    )
    .await?;
    Ok(())
}

/// The SDK entry of kit metadata: its name, vendor, version (from the image tag), and source.
pub(crate) fn sdk_metadata(
    project: &crate::lower::wire::ProjectInfo,
    source: &str,
    id: &Id,
) -> serde_json::Value {
    let version = source
        .rsplit_once(':')
        .map(|(_, tag)| tag.strip_prefix('v').unwrap_or(tag).to_string())
        .unwrap_or_default();
    serde_json::json!({
        "name": project.sdk.name,
        "vendor": project.sdk.vendor,
        "version": version,
        "source": source,
        "digest": id.digest().to_string(),
    })
}
