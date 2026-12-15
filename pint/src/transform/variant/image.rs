//! The `variant-image` transform (`//variants/<v>`): the `imgbuild` stage of
//! `build.Dockerfile`, through `build-variant-image` (which runs `rpm2img` with `imghelper`,
//! `partyplanner`, and `guest-images-helper`). `rpm2img` runs `ukisys`, so the transform stages
//! the multicall tools (docs/pint/03).
//!
//! Workspace layout: `bin/` (scripts, tools, and `template.ovf`), `local/{rpms,sbom-rpms}/`
//! (the `variant-repo` artifact), `build/external-kits/` (external kits and
//! `external-kit-metadata.json`), `certs/` and `roles/` (read by `imghelper` from `$HOME`),
//! `sbkeys/`, `eif/`, `.aws/`, and `.config/aws-kms-pkcs11/` (links to the secrets edo mounts
//! under `/run/secrets/`, see [`crate::secrets`]), and `output/` (the images).

use super::super::{
    BIN, Result, ScopedSource, Step, UniqueId, addr, build_id, cache_sources, config, needs_fetch,
    run_step, save_dir, stage_external_kits, stage_id, stage_scripts, status, target_arch,
    transform_ids,
};
use super::variant_vars;
use crate::lower::wire::VariantConfig;
use crate::tools::stage::ToolsBinary;
use async_trait::async_trait;
use build_scripts::{
    BUILD_VARIANT_IMAGE, GUEST_IMAGES_HELPER, IMGHELPER, PARTYPLANNER, RPM2IMG, Script,
};
use buildsys::manifest::{ImageFormat, SupportedArch};
use edo::context::{Addr, Context, Element, FromElement, Handle, Log};
use edo::environment::{Attachment, Environment};
use edo::storage::{Artifact, Id};
use edo::transform::{TransformImpl, TransformResult, TransformStatus};
use snafu::ensure;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub const SCRIPTS: &[Script] = &[
    BUILD_VARIANT_IMAGE,
    GUEST_IMAGES_HELPER,
    IMGHELPER,
    PARTYPLANNER,
    RPM2IMG,
];

/// The TUF root that `imghelper` installs for updog, relative to the project root. Without one,
/// the image gets a placeholder and cannot update; publishing (phase 4) provides the real one.
const ROOT_JSON: &str = "roles/root.json";

/// The container state `fetch-variant-rpms` leaves for the image stage.
const RPM_DBPATH: &str = "echo '%_dbpath %{_sharedstatedir}/rpm' >> /etc/rpm/macros";

/// The edo argument naming a CA bundle to install instead of the SDK's, as twoliter's
/// `BUILDSYS_CACERTS_BUNDLE_OVERRIDE` does.
pub const ARG_CACERTS_BUNDLE: &str = "cacerts-bundle";

fn tools() -> Result<ToolsBinary> {
    Ok(ToolsBinary::resolve()?)
}

pub struct ImageTransform {
    addr: Addr,
    environment: Addr,
    cfg: VariantConfig,
    arch: SupportedArch,
    build_id: (String, String),
    kits: Vec<ScopedSource>,
    sdk: Vec<ScopedSource>,
    repo: Addr,
    root_json: Option<Vec<u8>>,
    ovf_template: Option<Vec<u8>>,
    ca_bundle: Option<Vec<u8>>,
    signing: crate::secrets::SigningConfig,
}

#[async_trait]
impl FromElement for ImageTransform {
    type Error = super::super::Error;

    async fn new(element: &Element, ctx: &Context) -> Result<Self> {
        let cfg: VariantConfig = config(element)?;
        let arch = target_arch(ctx.args())?;
        let read = |path: PathBuf| -> Result<Option<Vec<u8>>> {
            match std::fs::read(&path) {
                Ok(bytes) => Ok(Some(bytes)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(source) => Err(super::super::Error::Read { path, source }),
            }
        };
        // edo's project directory is the working directory, not `--project`.
        let root = match element.config.get(crate::lower::PROJECT_ROOT) {
            Some(serde_json::Value::String(root)) => PathBuf::from(root),
            _ => ctx.project_dir().to_path_buf(),
        };
        let ca_bundle = match ctx.args().get(ARG_CACERTS_BUNDLE) {
            Some(path) => {
                Some(
                    std::fs::read(path).map_err(|source| super::super::Error::Read {
                        path: path.into(),
                        source,
                    })?,
                )
            }
            None => None,
        };
        Ok(Self {
            addr: element.addr.clone(),
            environment: element
                .environment
                .clone()
                .map_or_else(|| addr(crate::lower::SDK_ISOLATED), Ok)?,
            arch,
            build_id: build_id(ctx.args()),
            kits: super::super::scope_sources(element, ctx, "kits", arch).await?,
            sdk: super::super::scope_sources(element, ctx, "sdk", arch).await?,
            repo: addr(&cfg.repo)?,
            root_json: read(root.join(ROOT_JSON))?,
            ovf_template: read(root.join(&cfg.variant.dir).join("template.ovf"))?,
            ca_bundle,
            signing: super::signing_config(element, &root, ctx.args())?,
            cfg,
        })
    }
}

impl ImageTransform {
    fn sources(&self) -> Vec<&ScopedSource> {
        self.kits.iter().chain(&self.sdk).collect()
    }

    /// The signing material, resolved when the image is built: edo creates every transform for
    /// any command, and only an image build needs a complete profile.
    fn secrets(&self) -> Result<crate::secrets::SecretSet> {
        Ok(crate::secrets::image_secrets(
            &self.signing,
            super::image_signing(&self.cfg),
        )?)
    }

    /// Fails for variants pint cannot build yet. Checked at build time, not when the transform
    /// is created: edo creates every transform in the project for any command.
    fn check_supported(&self) -> Result<()> {
        let manifest = &self.cfg.variant.manifest;
        ensure!(
            manifest.image_format != Some(ImageFormat::Eif),
            super::super::InvalidSnafu {
                addr: self.addr.clone(),
                message: "EIF variants are supported from phase 3",
            }
        );
        ensure!(
            manifest.guest_images.as_ref().is_none_or(|g| g.is_empty()),
            super::super::InvalidSnafu {
                addr: self.addr.clone(),
                message: "guest images are supported from phase 3",
            }
        );
        super::check_arch(&self.addr, &self.cfg, self.arch)
    }

    async fn run(&self, log: &Log, ctx: &Handle, env: &Environment) -> TransformResult<Artifact> {
        self.check_supported()?;
        let id = self.get_unique_id(ctx).await?;
        let vars = vars(&self.cfg, self.arch, &self.build_id).map_err(|e| {
            super::super::Error::Invalid {
                addr: self.addr.clone(),
                message: e.to_string(),
            }
        })?;
        let home = env.expand(Path::new("")).await?;
        // `imgbuild` builds on the `repobuild` container, where `fetch-variant-rpms` set the
        // RPM database path that `rpm2img` installs with.
        snafu::ensure!(
            env.execute_privileged(log, &id, Path::new("."), RPM_DBPATH)
                .await?,
            super::super::StageSnafu {
                addr: self.addr.clone(),
                command: RPM_DBPATH,
            }
        );
        for step in steps(&home) {
            run_step(log, &id, env, &self.addr, &home, &step, &vars).await?;
        }
        save_dir(ctx, env, &id, Path::new("output"), self.arch, None).await
    }
}

/// The staged directories `build-variant-image` takes as flags, relative to the workspace.
const DIRS: [(&str, &str); 4] = [
    ("package-dir", "local/rpms"),
    ("sbom-package-dir", "local/sbom-rpms"),
    ("output-dir", "output"),
    ("external-kits-dir", "build/external-kits"),
];

/// The env `build-variant-image`, `rpm2img`, and `imghelper` read.
pub(crate) fn vars(
    cfg: &VariantConfig,
    arch: SupportedArch,
    build_id: &(String, String),
) -> std::result::Result<BTreeMap<String, String>, bottlerocket_variant::error::Error> {
    let mut vars = variant_vars(cfg)?;
    let (build_id, timestamp) = build_id;
    vars.extend([
        ("ARCH".to_string(), arch.to_string()),
        ("BUILD_ID".into(), build_id.clone()),
        ("BUILD_ID_TIMESTAMP".into(), timestamp.clone()),
        ("SOURCE_DATE_EPOCH".into(), timestamp.clone()),
        ("IMAGE_NAME".into(), "bottlerocket".into()),
        ("PRETTY_NAME".into(), "Bottlerocket OS".into()),
        ("GUEST_IMAGES".into(), String::new()),
        (
            "TWOLITER_VERSION".into(),
            format!("pint-{}", env!("CARGO_PKG_VERSION")),
        ),
    ]);
    Ok(vars)
}

/// The scripts the build runs, as the `imgbuild` stage of `build.Dockerfile` runs them. `home`
/// is the workspace.
pub(crate) fn steps(home: &Path) -> Vec<Step> {
    let mut args: Vec<String> = DIRS
        .iter()
        .map(|(flag, dir)| format!("--{flag}={}", home.join(dir).display()))
        .collect();
    args.push(format!(
        "--ovf-template={}",
        home.join(BIN).join("template.ovf").display()
    ));
    vec![Step::root(BUILD_VARIANT_IMAGE, args)]
}

#[async_trait]
impl TransformImpl for ImageTransform {
    async fn environment(&self) -> TransformResult<Addr> {
        Ok(self.environment.clone())
    }

    async fn get_unique_id(&self, ctx: &Handle) -> TransformResult<Id> {
        let mut id = UniqueId::new(&self.addr, &self.cfg)?;
        id.scripts(SCRIPTS)
            .steps(&steps(Path::new(super::super::ID_HOME)))
            .bytes("setup", RPM_DBPATH)
            .tools()
            .bytes("build-id", &self.build_id.0)
            .bytes("build-id-timestamp", &self.build_id.1)
            .bytes("root-json", self.root_json.as_deref().unwrap_or_default())
            .bytes(
                "ovf-template",
                self.ovf_template.as_deref().unwrap_or_default(),
            )
            .bytes("ca-bundle", self.ca_bundle.as_deref().unwrap_or_default())
            .secrets(&self.secrets()?.identities());
        for dep in transform_ids(ctx, &self.addr, std::slice::from_ref(&self.repo)).await? {
            id.id(&dep);
        }
        for s in self.sources() {
            id.id(&s.source.cached_unique_id(ctx).await?);
        }
        Ok(id.build(format!("{}-image", self.cfg.variant.name), self.arch))
    }

    async fn depends(&self) -> TransformResult<Vec<Addr>> {
        Ok(vec![self.repo.clone()])
    }

    /// The tools are resolved, and preflighted, only when the image is built.
    async fn attachments(&self, _ctx: &Handle) -> TransformResult<Vec<Attachment>> {
        let mut attachments = tools()?.attachments();
        attachments.extend(self.secrets()?.attachments());
        Ok(attachments)
    }

    async fn needs_prepare(&self, ctx: &Handle) -> TransformResult<bool> {
        needs_fetch(&self.sources(), ctx).await
    }

    async fn prepare(&self, log: &Log, ctx: &Handle) -> TransformResult<()> {
        cache_sources(&self.sources(), log, ctx).await
    }

    async fn stage(&self, log: &Log, ctx: &Handle, env: &Environment) -> TransformResult<()> {
        let id = self.get_unique_id(ctx).await?;
        let bin = Path::new(BIN);
        stage_scripts(log, &id, env, &self.addr, bin, SCRIPTS).await?;
        tools()?
            .stage(log, &id, env, bin)
            .await
            .map_err(super::super::Error::from)?;
        if let Some(ovf) = &self.ovf_template {
            env.write_bytes(&bin.join("template.ovf"), ovf).await?;
        }
        if let Some(bundle) = &self.ca_bundle {
            env.create_dir(Path::new("certs")).await?;
            env.write_bytes(Path::new("certs/ca-bundle.crt"), bundle)
                .await?;
        }
        // `imghelper` writes derived files next to the Secure Boot keys, and a zeroed shim
        // certificate when Secure Boot is off, so `sbkeys/` is a directory of links.
        env.create_dir(Path::new("sbkeys")).await?;
        super::super::stage_secret_links(log, &id, env, &self.addr, &self.secrets()?).await?;
        env.create_dir(Path::new("roles")).await?;
        let root_json = self.root_json.as_deref().unwrap_or(b"{}");
        env.write_bytes(Path::new("roles/root.json"), root_json)
            .await?;
        for (_, dir) in DIRS {
            env.create_dir(Path::new(dir)).await?;
        }
        for repo in transform_ids(ctx, &self.addr, std::slice::from_ref(&self.repo)).await? {
            stage_id(ctx, env, repo, Path::new("local")).await?;
        }
        stage_external_kits(
            ctx,
            env,
            &self.kits,
            &self.cfg.project,
            self.sdk.first(),
            Path::new("build/external-kits"),
            self.arch,
        )
        .await?;
        Ok(())
    }

    async fn transform(&self, log: &Log, ctx: &Handle, env: &Environment) -> TransformStatus {
        status(log, self.run(log, ctx, env).await)
    }

    fn can_shell(&self) -> bool {
        true
    }

    fn shell(&self, env: &Environment) -> TransformResult<()> {
        env.shell(Path::new("."))?;
        Ok(())
    }
}
