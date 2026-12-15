//! The `variant-migrations` transform (`//variants/<v>/migrations`): the `migrationbuild` stage
//! of `build.Dockerfile`, through `build-migrations` (which runs `rpm2migrations`).
//!
//! The artifact holds `<VERSION_ID>-<BUILD_ID>/` with the migrations archive and its links, or
//! a `.no-migrations` marker for a variant without in-place updates.
//!
//! Workspace layout: `bin/` (scripts), `build/rpms/<p>/` (the variant's packages),
//! `local/migrations/` (scratch), and `output/`.

use super::super::{
    BIN, Result, Step, UniqueId, cache_sources, needs_fetch, run_step, save_dir, stage_scripts,
    status, transform_ids,
};
use super::{BuildTree, archive_vars, check_arch};
use crate::lower::wire::VariantConfig;
use async_trait::async_trait;
use build_scripts::{BUILD_MIGRATIONS, RPM2MIGRATIONS, Script};
use buildsys::manifest::SupportedArch;
use edo::context::{Addr, Context, Element, FromElement, Handle, Log};
use edo::environment::Environment;
use edo::storage::{Artifact, Id};
use edo::transform::{TransformImpl, TransformResult, TransformStatus};
use std::collections::BTreeMap;
use std::path::Path;

pub const SCRIPTS: &[Script] = &[BUILD_MIGRATIONS, RPM2MIGRATIONS];

const OUTPUT: &str = "output";

pub struct MigrationsTransform {
    tree: BuildTree,
}

#[async_trait]
impl FromElement for MigrationsTransform {
    type Error = super::super::Error;

    async fn new(element: &Element, ctx: &Context) -> Result<Self> {
        Ok(Self {
            tree: BuildTree::new(element, ctx).await?,
        })
    }
}

/// The env `build-migrations` and `rpm2migrations` read.
pub(crate) fn vars(
    cfg: &VariantConfig,
    arch: SupportedArch,
    build_id: &(String, String),
) -> BTreeMap<String, String> {
    archive_vars(cfg, arch, build_id)
}

/// The script the build runs, as the `migrationbuild` stage runs it: as root from the
/// workspace. `home` is the workspace.
pub(crate) fn steps(home: &Path) -> Vec<Step> {
    vec![Step::root(
        BUILD_MIGRATIONS,
        vec![
            format!("--rpms-dir={}", home.join("build/rpms").display()),
            format!("--work-dir={}", home.join("local/migrations").display()),
            format!("--output-dir={}", home.join(OUTPUT).display()),
        ],
    )]
}

impl MigrationsTransform {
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
impl TransformImpl for MigrationsTransform {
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
        for dep in transform_ids(ctx, &tree.addr, &tree.packages).await? {
            id.id(&dep);
        }
        for s in &tree.sdk {
            id.id(&s.source.cached_unique_id(ctx).await?);
        }
        Ok(id.build(format!("{}-migrations", tree.cfg.variant.name), tree.arch))
    }

    async fn depends(&self) -> TransformResult<Vec<Addr>> {
        Ok(self.tree.packages.clone())
    }

    async fn needs_prepare(&self, ctx: &Handle) -> TransformResult<bool> {
        needs_fetch(&self.tree.sdk.iter().collect::<Vec<_>>(), ctx).await
    }

    async fn prepare(&self, log: &Log, ctx: &Handle) -> TransformResult<()> {
        cache_sources(&self.tree.sdk.iter().collect::<Vec<_>>(), log, ctx).await
    }

    async fn stage(&self, log: &Log, ctx: &Handle, env: &Environment) -> TransformResult<()> {
        let id = self.get_unique_id(ctx).await?;
        stage_scripts(log, &id, env, &self.tree.addr, Path::new(BIN), SCRIPTS).await?;
        env.create_dir(Path::new(OUTPUT)).await?;
        self.tree.stage(ctx, env, false).await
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
