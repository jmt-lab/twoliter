//! The `variant-kmodkit` transform (`//variants/<v>/kmodkit`): the `kmodkitbuild` stage of
//! `build.Dockerfile`, through `build-kmodkit` (which runs `rpm2kmodkit` with the SDK's
//! `/toolchain`).
//!
//! The artifact holds `<VERSION_ID>-<BUILD_ID>/` with the kmod kit archive and its links, or a
//! `.no-kmod-kit` marker for a variant without external kmod development.
//!
//! Workspace layout: `bin/` (scripts), `build/` (`rpms/<p>/`, `kits/<k>/<arch>/`, and
//! `external-kits/`, where the kernel archive RPM usually comes from a kit), `local/archives/`
//! (scratch), and `output/`.

use super::super::{
    BIN, Result, Step, UniqueId, cache_sources, needs_fetch, run_step, save_dir, stage_scripts,
    status, transform_ids,
};
use super::{BuildTree, archive_vars, check_arch};
use crate::lower::wire::VariantConfig;
use async_trait::async_trait;
use build_scripts::{BUILD_KMODKIT, RPM2KMODKIT, Script};
use buildsys::manifest::SupportedArch;
use edo::context::{Addr, Context, Element, FromElement, Handle, Log};
use edo::environment::Environment;
use edo::storage::{Artifact, Id};
use edo::transform::{TransformImpl, TransformResult, TransformStatus};
use std::collections::BTreeMap;
use std::path::Path;

pub const SCRIPTS: &[Script] = &[BUILD_KMODKIT, RPM2KMODKIT];

const OUTPUT: &str = "output";

/// `kmodkitbuild` runs from `/tmp`.
const WORKDIR: &str = "/tmp";

pub struct KmodkitTransform {
    tree: BuildTree,
}

#[async_trait]
impl FromElement for KmodkitTransform {
    type Error = super::super::Error;

    async fn new(element: &Element, ctx: &Context) -> Result<Self> {
        Ok(Self {
            tree: BuildTree::new(element, ctx).await?,
        })
    }
}

/// The env `build-kmodkit` and `rpm2kmodkit` read. `PACKAGES` is the manifest's
/// `included-packages`, as buildsys passes it.
pub(crate) fn vars(
    cfg: &VariantConfig,
    arch: SupportedArch,
    build_id: &(String, String),
) -> BTreeMap<String, String> {
    let mut vars = archive_vars(cfg, arch, build_id);
    vars.insert(
        "PACKAGES".into(),
        cfg.variant
            .manifest
            .included_packages
            .clone()
            .unwrap_or_default()
            .join(" "),
    );
    vars
}

/// The script the build runs, as root from `/tmp` like the `kmodkitbuild` stage. `home` is the
/// workspace.
pub(crate) fn steps(home: &Path) -> Vec<Step> {
    vec![Step {
        script: BUILD_KMODKIT,
        args: vec![
            format!("--build-dir={}", home.join("build").display()),
            format!("--work-dir={}", home.join("local/archives").display()),
            format!("--output-dir={}", home.join(OUTPUT).display()),
        ],
        dir: WORKDIR,
        root: true,
    }]
}

impl KmodkitTransform {
    fn all_depends(&self) -> Vec<Addr> {
        self.tree
            .packages
            .iter()
            .chain(&self.tree.local_kits)
            .cloned()
            .collect()
    }

    async fn run(&self, log: &Log, ctx: &Handle, env: &Environment) -> TransformResult<Artifact> {
        let tree = &self.tree;
        check_arch(&tree.addr, &tree.cfg, tree.arch)?;
        let id = self.get_unique_id(ctx).await?;
        let home = env.expand(Path::new("")).await?;
        let vars = vars(&tree.cfg, tree.arch, &tree.build_id);
        for step in steps(&home) {
            run_step(log, &id, env, &tree.addr, &home, &step, &vars).await?;
        }
        save_dir(ctx, env, &id, Path::new(OUTPUT), tree.arch, None).await
    }
}

#[async_trait]
impl TransformImpl for KmodkitTransform {
    async fn environment(&self) -> TransformResult<Addr> {
        Ok(self.tree.environment.clone())
    }

    async fn get_unique_id(&self, ctx: &Handle) -> TransformResult<Id> {
        let tree = &self.tree;
        let mut id = UniqueId::new(&tree.addr, &tree.cfg)?;
        id.scripts(SCRIPTS)
            .steps(&steps(Path::new(super::super::ID_HOME)))
            .bytes("build-id", &tree.build_id.0)
            .bytes("build-id-timestamp", &tree.build_id.1);
        for dep in transform_ids(ctx, &tree.addr, &self.all_depends()).await? {
            id.id(&dep);
        }
        for s in tree.sources() {
            id.id(&s.source.cached_unique_id(ctx).await?);
        }
        Ok(id.build(format!("{}-kmodkit", tree.cfg.variant.name), tree.arch))
    }

    async fn depends(&self) -> TransformResult<Vec<Addr>> {
        Ok(self.all_depends())
    }

    async fn needs_prepare(&self, ctx: &Handle) -> TransformResult<bool> {
        needs_fetch(&self.tree.sources(), ctx).await
    }

    async fn prepare(&self, log: &Log, ctx: &Handle) -> TransformResult<()> {
        cache_sources(&self.tree.sources(), log, ctx).await
    }

    async fn stage(&self, log: &Log, ctx: &Handle, env: &Environment) -> TransformResult<()> {
        let id = self.get_unique_id(ctx).await?;
        stage_scripts(log, &id, env, &self.tree.addr, Path::new(BIN), SCRIPTS).await?;
        env.create_dir(Path::new(OUTPUT)).await?;
        self.tree.stage(ctx, env, true).await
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
