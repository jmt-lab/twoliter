//! The `variant-repack` transform (`//variants/<v>/repack`): the `imgrepack` stage of
//! `build.Dockerfile`, through `repack-variant-image` (which runs `img2img`, or `eif2eif` for
//! EIF variants). Both run `ukisys`, `pcrsys`, or `eif-builder`, so the transform stages the
//! multicall tools, and re-signing may call AWS KMS, so it runs in `//sdk-open`, as twoliter's
//! stage runs with `--network host`.
//!
//! The input is the `variant-image` artifact of the variant by default. With
//! `pint build repack --input-dir DIR`, it is a `local` source of `DIR` in the `images` scope
//! instead, so images built elsewhere can be re-signed.
//!
//! Workspace layout: as for `variant-image` (`bin/`, `certs/`, `roles/`, and the secret links),
//! plus `input/<version-full>/` (the images to repack) and `output/`.

use super::super::{
    BIN, Result, ScopedSource, Step, UniqueId, addr, build_id, cache_sources, config, needs_fetch,
    run_step, save_dir, stage_id, status, target_arch, transform_ids,
};
use super::image::ImageFiles;
use crate::lower::wire::VariantConfig;
use async_trait::async_trait;
use build_scripts::{
    EIF_SIGN_HELPER, EIF2EIF, IMG2IMG, IMGHELPER, PARTYPLANNER, REPACK_VARIANT_IMAGE, Script,
};
use buildsys::manifest::SupportedArch;
use edo::context::{Addr, Context, Element, FromElement, Handle, Log};
use edo::environment::{Attachment, Environment};
use edo::storage::{Artifact, Id};
use edo::transform::{TransformImpl, TransformResult, TransformStatus};
use std::path::{Path, PathBuf};

pub const SCRIPTS: &[Script] = &[
    EIF_SIGN_HELPER,
    EIF2EIF,
    IMG2IMG,
    IMGHELPER,
    PARTYPLANNER,
    REPACK_VARIANT_IMAGE,
];

/// The source scope of images given with `--input-dir`.
pub const IMAGES_SCOPE: &str = "images";

const INPUT: &str = "input";
const OUTPUT: &str = "output";

/// Where the images to repack come from.
enum Input {
    /// The variant's `variant-image` artifact, which holds `<version-full>/`.
    Artifact(Addr),
    /// A host directory of images, as `build/images/<arch>-<v>/<version-full>/` holds them.
    Local(ScopedSource),
}

pub struct RepackTransform {
    addr: Addr,
    environment: Addr,
    cfg: VariantConfig,
    arch: SupportedArch,
    build_id: (String, String),
    input: Input,
    sdk: Vec<ScopedSource>,
    files: ImageFiles,
}

#[async_trait]
impl FromElement for RepackTransform {
    type Error = super::super::Error;

    async fn new(element: &Element, ctx: &Context) -> Result<Self> {
        let cfg: VariantConfig = config(element)?;
        let arch = target_arch(ctx.args())?;
        let mut images = super::super::scope_sources(element, ctx, IMAGES_SCOPE, arch).await?;
        let input = match images.pop() {
            Some(local) => Input::Local(local),
            None => Input::Artifact(addr(&crate::lower::variant_addr(&cfg.variant.name))?),
        };
        Ok(Self {
            addr: element.addr.clone(),
            environment: element
                .environment
                .clone()
                .map_or_else(|| addr(crate::lower::SDK_OPEN), Ok)?,
            arch,
            build_id: build_id(ctx.args()),
            input,
            sdk: super::super::scope_sources(element, ctx, "sdk", arch).await?,
            files: ImageFiles::load(element, ctx, &cfg)?,
            cfg,
        })
    }
}

/// `<VERSION_ID>-<BUILD_ID>`, the directory the images are in.
fn version_full(cfg: &VariantConfig, build_id: &(String, String)) -> String {
    format!("{}-{}", cfg.project.release_version, build_id.0)
}

/// The script the build runs, as the `imgrepack` stage runs it. `home` is the workspace.
pub(crate) fn steps(cfg: &VariantConfig, build_id: &(String, String), home: &Path) -> Vec<Step> {
    vec![Step::root(
        REPACK_VARIANT_IMAGE,
        vec![
            format!(
                "--input-dir={}",
                home.join(INPUT).join(version_full(cfg, build_id)).display()
            ),
            format!("--output-dir={}", home.join(OUTPUT).display()),
            format!(
                "--ovf-template={}",
                home.join(BIN).join("template.ovf").display()
            ),
        ],
    )]
}

impl RepackTransform {
    fn depends_on(&self) -> Vec<Addr> {
        match &self.input {
            Input::Artifact(at) => vec![at.clone()],
            Input::Local(_) => Vec::new(),
        }
    }

    fn sources(&self) -> Vec<&ScopedSource> {
        let local = match &self.input {
            Input::Local(s) => Some(s),
            Input::Artifact(_) => None,
        };
        local.into_iter().chain(&self.sdk).collect()
    }

    async fn run(&self, log: &Log, ctx: &Handle, env: &Environment) -> TransformResult<Artifact> {
        super::check_arch(&self.addr, &self.cfg, self.arch)?;
        let id = self.get_unique_id(ctx).await?;
        let home = env.expand(Path::new("")).await?;
        // `RepackVariantBuildArgs` are the image build's.
        let vars =
            super::image::vars(&self.cfg, self.arch, &self.build_id, &home).map_err(|e| {
                super::super::Error::Invalid {
                    addr: self.addr.clone(),
                    message: e.to_string(),
                }
            })?;
        for step in steps(&self.cfg, &self.build_id, &home) {
            run_step(log, &id, env, &self.addr, &home, &step, &vars).await?;
        }
        save_dir(ctx, env, &id, Path::new(OUTPUT), self.arch, None).await
    }
}

#[async_trait]
impl TransformImpl for RepackTransform {
    async fn environment(&self) -> TransformResult<Addr> {
        Ok(self.environment.clone())
    }

    async fn get_unique_id(&self, ctx: &Handle) -> TransformResult<Id> {
        let mut id = UniqueId::new(&self.addr, &self.cfg)?;
        id.scripts(SCRIPTS)
            .steps(&steps(
                &self.cfg,
                &self.build_id,
                Path::new(super::super::ID_HOME),
            ))
            .tools()
            .bytes("build-id", &self.build_id.0)
            .bytes("build-id-timestamp", &self.build_id.1);
        self.files.hash(&mut id)?;
        for dep in transform_ids(ctx, &self.addr, &self.depends_on()).await? {
            id.id(&dep);
        }
        for s in self.sources() {
            id.id(&s.source.cached_unique_id(ctx).await?);
        }
        Ok(id.build(format!("{}-repack", self.cfg.variant.name), self.arch))
    }

    async fn depends(&self) -> TransformResult<Vec<Addr>> {
        Ok(self.depends_on())
    }

    async fn attachments(&self, _ctx: &Handle) -> TransformResult<Vec<Attachment>> {
        Ok(self.files.attachments()?)
    }

    async fn needs_prepare(&self, ctx: &Handle) -> TransformResult<bool> {
        needs_fetch(&self.sources(), ctx).await
    }

    async fn prepare(&self, log: &Log, ctx: &Handle) -> TransformResult<()> {
        cache_sources(&self.sources(), log, ctx).await
    }

    async fn stage(&self, log: &Log, ctx: &Handle, env: &Environment) -> TransformResult<()> {
        let id = self.get_unique_id(ctx).await?;
        self.files.stage(log, &id, env, &self.addr, SCRIPTS).await?;
        env.create_dir(Path::new(OUTPUT)).await?;
        match &self.input {
            Input::Artifact(at) => {
                for image in transform_ids(ctx, &self.addr, std::slice::from_ref(at)).await? {
                    stage_id(ctx, env, image, Path::new(INPUT)).await?;
                }
            }
            Input::Local(source) => {
                let dir = PathBuf::from(INPUT).join(version_full(&self.cfg, &self.build_id));
                stage_id(ctx, env, source.source.cached_unique_id(ctx).await?, &dir).await?;
            }
        }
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
