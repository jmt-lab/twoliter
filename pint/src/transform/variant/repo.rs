//! The `variant-repo` transform (`//variants/<v>/repo`): the `rpm-macros-and-bconds` and
//! `repobuild` stages of `build.Dockerfile`, through `rpm-macros-and-bconds`,
//! `build-metadata-rpm`, and `fetch-variant-rpms`.
//!
//! The artifact holds `rpms/` and `sbom-rpms/`, the RPMs the image installs.
//!
//! Workspace layout: `bin/` (scripts), `build/rpms/<p>/`, `build/kits/<k>/<arch>/`,
//! `build/external-kits/<v>/<k>/<arch>/`, and `local/{rpms,sbom-rpms}/` (the output). The
//! metadata RPM is built under `/home/builder/rpmbuild`, which `rpm-macros-and-bconds` sets as
//! `%_topdir`.

use super::super::{
    BIN, Result, ScopedSource, Step, UniqueId, addr, addrs, build_id, cache_sources, config,
    needs_fetch, repo_vars, run_step, save_dir, stage_external_kits, stage_id, stage_scripts,
    status, target_arch, transform_ids,
};
use super::{check_arch, variant_vars};
use crate::lower::wire::VariantConfig;
use async_trait::async_trait;
use build_scripts::{
    BUILD_METADATA_RPM, FETCH_VARIANT_RPMS, METADATA_SPEC, RPM_LOCAL_REPO, RPM_MACROS_AND_BCONDS,
    Script,
};
use buildsys::manifest::SupportedArch;
use edo::context::{Addr, Context, Element, FromElement, Handle, Log};
use edo::environment::Environment;
use edo::storage::{Artifact, Id};
use edo::transform::{TransformImpl, TransformResult, TransformStatus};
use std::collections::BTreeMap;
use std::path::Path;

pub const SCRIPTS: &[Script] = &[
    BUILD_METADATA_RPM,
    FETCH_VARIANT_RPMS,
    METADATA_SPEC,
    RPM_LOCAL_REPO,
    RPM_MACROS_AND_BCONDS,
];

/// The metadata RPM's rpmbuild tree, fixed by `rpm-macros-and-bconds`.
const METADATA_RPMS: &str = "/home/builder/rpmbuild/RPMS";

pub struct RepoTransform {
    addr: Addr,
    environment: Addr,
    cfg: VariantConfig,
    arch: SupportedArch,
    build_id: (String, String),
    kits: Vec<ScopedSource>,
    sdk: Vec<ScopedSource>,
    packages: Vec<Addr>,
    local_kits: Vec<Addr>,
}

#[async_trait]
impl FromElement for RepoTransform {
    type Error = super::super::Error;

    async fn new(element: &Element, ctx: &Context) -> Result<Self> {
        let cfg: VariantConfig = config(element)?;
        let arch = target_arch(ctx.args())?;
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
            packages: addrs(&cfg.packages)?,
            local_kits: addrs(&cfg.local_kits)?,
            cfg,
        })
    }
}

impl RepoTransform {
    fn sources(&self) -> Vec<&ScopedSource> {
        self.kits.iter().chain(&self.sdk).collect()
    }

    fn all_depends(&self) -> Vec<Addr> {
        self.packages
            .iter()
            .chain(&self.local_kits)
            .cloned()
            .collect()
    }

    async fn run(&self, log: &Log, ctx: &Handle, env: &Environment) -> TransformResult<Artifact> {
        check_arch(&self.addr, &self.cfg, self.arch)?;
        let id = self.get_unique_id(ctx).await?;
        let vars = vars(&self.cfg, self.arch, &self.build_id).map_err(|e| {
            super::super::Error::Invalid {
                addr: self.addr.clone(),
                message: e.to_string(),
            }
        })?;
        let home = env.expand(Path::new("")).await?;
        let mkdir = format!("mkdir -p {BUILDER}/rpmbuild/SPECS");
        snafu::ensure!(
            env.execute(log, &id, Path::new("."), &mkdir).await?,
            super::super::StageSnafu {
                addr: self.addr.clone(),
                command: mkdir,
            }
        );
        for step in steps(&home) {
            run_step(log, &id, env, &self.addr, &home, &step, &vars).await?;
        }
        save_dir(ctx, env, &id, Path::new("local"), self.arch, None).await
    }
}

/// The staged directories `fetch-variant-rpms` takes as flags, relative to the workspace.
const DIRS: [(&str, &str); 5] = [
    ("rpms-dir", "build/rpms"),
    ("kits-dir", "build/kits"),
    ("external-kits-dir", "build/external-kits"),
    ("package-dir", "local/rpms"),
    ("sbom-package-dir", "local/sbom-rpms"),
];

/// The env the scripts read.
pub(crate) fn vars(
    cfg: &VariantConfig,
    arch: SupportedArch,
    build_id: &(String, String),
) -> std::result::Result<BTreeMap<String, String>, bottlerocket_variant::error::Error> {
    let names = |named: &[crate::lower::wire::Named]| -> Vec<String> {
        named.iter().map(|n| n.name.clone()).collect()
    };
    let external: Vec<(String, String)> = cfg
        .external_kits
        .iter()
        .map(|k| (k.vendor.clone(), k.name.clone()))
        .collect();
    let mut vars = variant_vars(cfg)?;
    vars.extend(repo_vars(
        arch,
        &names(&cfg.packages),
        &names(&cfg.local_kits),
        &external,
    ));
    vars.insert("PACKAGES".into(), cfg.installed.join(" "));
    let (_, timestamp) = build_id;
    vars.insert("BUILD_ID_TIMESTAMP".into(), timestamp.clone());
    vars.insert("SOURCE_DATE_EPOCH".into(), timestamp.clone());
    Ok(vars)
}

/// The builder's home, which holds the generated macros and the metadata spec. It is the SDK's,
/// not in the workspace: `rpm-macros-and-bconds` sets `%_topdir` to its `rpmbuild/`, and
/// `build-metadata-rpm` looks for the RPMs relative to its working directory.
const BUILDER: &str = "/home/builder";

/// The scripts the build runs, in order, as the `rpm-macros-and-bconds` and `repobuild`
/// stages of `build.Dockerfile` run them. `home` is the workspace.
pub(crate) fn steps(home: &Path) -> Vec<Step> {
    let mut fetch = vec![format!("--metadata-rpms-dir={METADATA_RPMS}")];
    fetch.extend(
        DIRS.iter()
            .map(|(flag, dir)| format!("--{flag}={}", home.join(dir).display())),
    );
    vec![
        Step::builder(RPM_MACROS_AND_BCONDS, vec![], BUILDER),
        Step::builder(
            BUILD_METADATA_RPM,
            vec![format!(
                "--spec={}",
                home.join(BIN).join(METADATA_SPEC.name).display()
            )],
            BUILDER,
        ),
        Step::root(FETCH_VARIANT_RPMS, fetch),
    ]
}

#[async_trait]
impl TransformImpl for RepoTransform {
    async fn environment(&self) -> TransformResult<Addr> {
        Ok(self.environment.clone())
    }

    async fn get_unique_id(&self, ctx: &Handle) -> TransformResult<Id> {
        let mut id = UniqueId::new(&self.addr, &self.cfg)?;
        id.scripts(SCRIPTS)
            .steps(&steps(Path::new(super::super::ID_HOME)))
            .bytes("build-id-timestamp", &self.build_id.1);
        for dep in transform_ids(ctx, &self.addr, &self.all_depends()).await? {
            id.id(&dep);
        }
        for s in self.sources() {
            id.id(&s.source.cached_unique_id(ctx).await?);
        }
        Ok(id.build(format!("{}-repo", self.cfg.variant.name), self.arch))
    }

    async fn depends(&self) -> TransformResult<Vec<Addr>> {
        Ok(self.all_depends())
    }

    async fn needs_prepare(&self, ctx: &Handle) -> TransformResult<bool> {
        needs_fetch(&self.sources(), ctx).await
    }

    async fn prepare(&self, log: &Log, ctx: &Handle) -> TransformResult<()> {
        cache_sources(&self.sources(), log, ctx).await
    }

    async fn stage(&self, log: &Log, ctx: &Handle, env: &Environment) -> TransformResult<()> {
        let id = self.get_unique_id(ctx).await?;
        stage_scripts(log, &id, env, &self.addr, Path::new(BIN), SCRIPTS).await?;
        for (_, dir) in DIRS {
            env.create_dir(Path::new(dir)).await?;
        }
        for dep in transform_ids(ctx, &self.addr, &self.packages).await? {
            stage_id(ctx, env, dep, Path::new("build/rpms")).await?;
        }
        for (named, kit) in self
            .cfg
            .local_kits
            .iter()
            .zip(transform_ids(ctx, &self.addr, &self.local_kits).await?)
        {
            let dir = Path::new("build/kits")
                .join(&named.name)
                .join(self.arch.to_string());
            stage_id(ctx, env, kit, &dir).await?;
        }
        stage_external_kits(
            ctx,
            env,
            &self.kits,
            &self.cfg.project,
            None,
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
