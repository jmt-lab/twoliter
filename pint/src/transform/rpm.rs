//! The `rpm` transform: builds one package's RPMs (`//packages/<p>`).
//!
//! Runs the `rpmbuild` stage of `build.Dockerfile` through its scripts: `rpmbuild-prepare`,
//! `builder-group-rpm`, `rpmbuild-builddep`, `rpmbuild-package`, and `rpmbuild-collect`. The
//! artifact holds `<package>/*.rpm`, the layout `--rpms-dir` expects.
//!
//! Workspace layout:
//!
//! | Path | Contents |
//! |---|---|
//! | `bin/` | the scripts |
//! | `builder/` | the rpmbuild tree, copied to the builder's home `/home/builder` to build |
//! | `pkg/` | the package directory, its external files, and their vendored modules (`--sources-dir`) |
//! | `build/rpms/<p>/` | RPMs of the packages it requires (`--rpms-dir`) |
//! | `build/kits/<k>/<arch>/` | local kits it requires (`--kits-dir`) |
//! | `build/external-kits/<v>/<k>/<arch>/` | external kits (`--external-kits-dir`) |
//! | `builder/rpmbuild/BUILD/sources/` | the project's `sources/` tree, for source groups |
//! | `builder/rpmbuild/.cargo/` | the vendored crates of `sources/` |
//! | `builder/rpmbuild/BUILD/sources/<m>/vendor/` | the vendored Go modules of `sources/` |
//! | `output/<p>/` | the built RPMs |

use super::{
    BIN, Result, ScopedSource, Step, UniqueId, addr, addrs, build_id, cache_sources, config,
    needs_fetch, repo_vars, run_step, save_dir, stage_external_kits, stage_file, stage_id,
    stage_scripts, status, target_arch, transform_ids,
};
use crate::lower::wire::RpmConfig;
use async_trait::async_trait;
use build_scripts::{
    BUILDER_GROUP_RPM, BUILDER_GROUP_SPEC, RPM_LOCAL_REPO, RPMBUILD_BUILDDEP, RPMBUILD_COLLECT,
    RPMBUILD_PACKAGE, RPMBUILD_PREPARE, Script,
};
use buildsys::manifest::SupportedArch;
use edo::context::{Addr, Context, Element, FromElement, Handle, Log};
use edo::environment::{Attachment, Environment};
use edo::storage::{Artifact, Id};
use edo::transform::{TransformImpl, TransformResult, TransformStatus};
use std::collections::BTreeMap;
use std::path::Path;

pub const SCRIPTS: &[Script] = &[
    BUILDER_GROUP_RPM,
    BUILDER_GROUP_SPEC,
    RPM_LOCAL_REPO,
    RPMBUILD_BUILDDEP,
    RPMBUILD_COLLECT,
    RPMBUILD_PACKAGE,
    RPMBUILD_PREPARE,
];

/// Where the module-signing key is mounted for packages that set `module-signing`. For other
/// packages it is absent, and `rpmbuild-package` builds without signing.
const MODULE_SIGNING_KEY: &str = "/run/secrets/module-signing-key.pem";

pub struct RpmTransform {
    addr: Addr,
    environment: Addr,
    cfg: RpmConfig,
    arch: SupportedArch,
    build_id: (String, String),
    package: Vec<ScopedSource>,
    files: Vec<ScopedSource>,
    kits: Vec<ScopedSource>,
    sources: Vec<ScopedSource>,
    /// The resolved SDK, which the build runs in: only its id is used.
    sdk: Vec<ScopedSource>,
    depends: Vec<Addr>,
    local_kits: Vec<Addr>,
    vendored: Option<Addr>,
    go_vendored: Option<Addr>,
    bundles: Vec<Addr>,
}

#[async_trait]
impl FromElement for RpmTransform {
    type Error = super::Error;

    async fn new(element: &Element, ctx: &Context) -> Result<Self> {
        let cfg: RpmConfig = config(element)?;
        let arch = target_arch(ctx.args())?;
        Ok(Self {
            addr: element.addr.clone(),
            environment: element
                .environment
                .clone()
                .map_or_else(|| addr(crate::lower::SDK_ISOLATED), Ok)?,
            arch,
            build_id: build_id(ctx.args()),
            package: super::scope_sources(element, ctx, "package", arch).await?,
            files: super::scope_sources(element, ctx, "files", arch).await?,
            kits: super::scope_sources(element, ctx, "kits", arch).await?,
            sources: super::scope_sources(element, ctx, "sources", arch).await?,
            sdk: super::scope_sources(element, ctx, "sdk", arch).await?,
            depends: addrs(&cfg.depends)?,
            local_kits: addrs(&cfg.local_kits)?,
            vendored: cfg.vendored.as_deref().map(addr).transpose()?,
            go_vendored: cfg.go_vendored.as_deref().map(addr).transpose()?,
            bundles: cfg.bundles.iter().map(|a| addr(a)).collect::<Result<_>>()?,
            cfg,
        })
    }
}

impl RpmTransform {
    fn all_sources(&self) -> Vec<&ScopedSource> {
        self.package
            .iter()
            .chain(&self.files)
            .chain(&self.kits)
            .chain(&self.sources)
            .collect()
    }

    /// The module-signing key, for packages that sign their kernel modules.
    fn secrets(&self) -> Result<Vec<edo::environment::Secret>> {
        Ok(if self.cfg.package.module_signing {
            vec![crate::secrets::module_signing_key()?.secret()]
        } else {
            Vec::new()
        })
    }

    fn all_depends(&self) -> Vec<Addr> {
        self.depends
            .iter()
            .chain(&self.local_kits)
            .chain(&self.vendored)
            .chain(&self.go_vendored)
            .chain(&self.bundles)
            .cloned()
            .collect()
    }

    async fn run(&self, log: &Log, ctx: &Handle, env: &Environment) -> TransformResult<Artifact> {
        let id = self.get_unique_id(ctx).await?;
        let vars = vars(&self.cfg, self.arch, &self.build_id);
        let home = env.expand(Path::new("")).await?;

        // The rpmbuild tree is staged in the workspace and built in the SDK's builder home, as
        // in `build.Dockerfile`: the build directory ends up in debug info, and so in build ids.
        let spec = Path::new("pkg").join(&self.cfg.package.spec);
        let setup = format!(
            "cp -a {STAGED}/. {BUILDER}/ && cp {} {}",
            edo::environment::shell_quote_path(&spec),
            edo::environment::shell_quote_path(
                &Path::new(BUILDER).join(format!("{}.spec", self.cfg.package.rpm_name))
            )
        );
        snafu::ensure!(
            env.execute(log, &id, Path::new("."), &setup).await?,
            super::StageSnafu {
                addr: self.addr.clone(),
                command: setup,
            }
        );
        env.create_dir(&Path::new(OUTPUT).join(&self.cfg.package.name))
            .await?;
        for step in steps(&self.cfg, &home) {
            run_step(log, &id, env, &self.addr, &home, &step, &vars).await?;
            if step.script == RPMBUILD_PREPARE && self.cfg.variant_scope.is_some() {
                snafu::ensure!(
                    env.execute(log, &id, Path::new(BUILDER), VARIANT_MACROS_SETUP)
                        .await?,
                    super::StageSnafu {
                        addr: self.addr.clone(),
                        command: VARIANT_MACROS_SETUP,
                    }
                );
            }
        }
        save_dir(ctx, env, &id, Path::new(OUTPUT), self.arch, None).await
    }
}

const OUTPUT: &str = "output";

/// The variant macros of a variant-sensitive instance, staged in the builder's home. Hidden, so
/// `rpmbuild-prepare` does not move it into `SOURCES/`.
const VARIANT_MACROS: &str = ".variant.rpmmacros";

/// Run after `rpmbuild-prepare` writes `.rpmmacros`, so the variant's macros come last.
const VARIANT_MACROS_SETUP: &str = "cat .variant.rpmmacros >> .rpmmacros";

/// The builder's home in the SDK, where the spec and the rpmbuild tree are built.
const BUILDER: &str = "/home/builder";

/// Where the builder's home is staged, relative to the workspace.
const STAGED: &str = "builder";

/// The staged directories `rpmbuild-builddep` takes as flags, relative to the workspace.
const DIRS: [(&str, &str); 4] = [
    ("rpms-dir", "build/rpms"),
    ("kits-dir", "build/kits"),
    ("external-kits-dir", "build/external-kits"),
    ("sources-dir", "pkg"),
];

/// The env `rpm-local-repo` and the rpmbuild scripts read.
pub(crate) fn vars(
    cfg: &RpmConfig,
    arch: SupportedArch,
    build_id: &(String, String),
) -> BTreeMap<String, String> {
    let packages: Vec<String> = cfg.depends.iter().map(|d| d.name.clone()).collect();
    let local_kits: Vec<String> = cfg.local_kits.iter().map(|k| k.name.clone()).collect();
    let external: Vec<(String, String)> = cfg
        .external_kits
        .iter()
        .map(|k| (k.vendor.clone(), k.name.clone()))
        .collect();
    let mut vars = repo_vars(arch, &packages, &local_kits, &external);
    let (build_id, timestamp) = build_id;
    vars.insert("PACKAGE".into(), cfg.package.rpm_name.clone());
    vars.insert("BUILD_ID".into(), build_id.clone());
    vars.insert("BUILD_ID_TIMESTAMP".into(), timestamp.clone());
    vars.insert("SOURCE_DATE_EPOCH".into(), timestamp.clone());
    // Upstream tarballs may carry owners that do not map inside a rootless container, where
    // the builder is root.
    vars.insert("TAR_OPTIONS".into(), "--no-same-owner".into());
    // The kernel records the build host in its version string; buildsys builds in BuildKit,
    // whose containers are all named `buildkitsandbox`, while edo's are named by container id.
    vars.insert("KBUILD_BUILD_HOST".into(), BUILD_HOST.into());
    vars
}

/// The hostname of a BuildKit build container, which buildsys builds packages in.
const BUILD_HOST: &str = "buildkitsandbox";

/// The scripts the build runs, in order, as the `rpmbuild` stage of `build.Dockerfile` runs
/// them. `home` is the workspace.
pub(crate) fn steps(cfg: &RpmConfig, home: &Path) -> Vec<Step> {
    let path = |rel: &str| home.join(rel).display().to_string();
    vec![
        Step::builder(RPMBUILD_PREPARE, vec![], BUILDER),
        Step::builder(
            BUILDER_GROUP_RPM,
            vec![format!(
                "--spec={}",
                path(&format!("{BIN}/{}", BUILDER_GROUP_SPEC.name))
            )],
            BUILDER,
        ),
        Step {
            script: RPMBUILD_BUILDDEP,
            args: DIRS
                .iter()
                .map(|(flag, dir)| format!("--{flag}={}", path(dir)))
                .collect(),
            dir: BUILDER,
            root: true,
        },
        Step::builder(
            RPMBUILD_PACKAGE,
            vec![format!("--module-signing-key={MODULE_SIGNING_KEY}")],
            BUILDER,
        ),
        Step::root(
            RPMBUILD_COLLECT,
            vec![
                format!("--rpmbuild-dir={}", path(&format!("{BUILDER}/rpmbuild"))),
                format!(
                    "--output-dir={}",
                    path(&format!("{OUTPUT}/{}", cfg.package.name))
                ),
            ],
        ),
    ]
}

#[async_trait]
impl TransformImpl for RpmTransform {
    async fn environment(&self) -> TransformResult<Addr> {
        Ok(self.environment.clone())
    }

    async fn get_unique_id(&self, ctx: &Handle) -> TransformResult<Id> {
        let mut id = UniqueId::new(&self.addr, &self.cfg)?;
        id.scripts(SCRIPTS)
            .steps(&steps(&self.cfg, Path::new(super::ID_HOME)))
            .bytes("builder", BUILDER)
            .bytes("build-host", BUILD_HOST)
            .bytes("build-id", &self.build_id.0)
            .bytes("build-id-timestamp", &self.build_id.1);
        if self.cfg.variant_scope.is_some() {
            id.bytes("variant-setup", VARIANT_MACROS_SETUP);
        }
        let identities: Vec<String> = self.secrets()?.iter().map(|s| s.identity()).collect();
        id.secrets(&identities);
        for dep in transform_ids(ctx, &self.addr, &self.all_depends()).await? {
            id.id(&dep);
        }
        for s in self.all_sources().into_iter().chain(&self.sdk) {
            id.id(&s.source.cached_unique_id(ctx).await?);
        }
        Ok(id.build(self.addr.to_id(), self.arch))
    }

    async fn depends(&self) -> TransformResult<Vec<Addr>> {
        Ok(self.all_depends())
    }

    async fn attachments(&self, _ctx: &Handle) -> TransformResult<Vec<Attachment>> {
        Ok(self
            .secrets()?
            .into_iter()
            .map(Attachment::Secret)
            .collect())
    }

    async fn needs_prepare(&self, ctx: &Handle) -> TransformResult<bool> {
        needs_fetch(&self.all_sources(), ctx).await
    }

    async fn prepare(&self, log: &Log, ctx: &Handle) -> TransformResult<()> {
        cache_sources(&self.all_sources(), log, ctx).await
    }

    async fn stage(&self, log: &Log, ctx: &Handle, env: &Environment) -> TransformResult<()> {
        let id = self.get_unique_id(ctx).await?;
        stage_scripts(log, &id, env, &self.addr, Path::new(BIN), SCRIPTS).await?;
        let rpmbuild = Path::new(STAGED).join("rpmbuild");
        for dir in ["BUILD", "RPMS", "SOURCES", "SPECS"] {
            env.create_dir(&rpmbuild.join(dir)).await?;
        }
        for (_, dir) in DIRS {
            env.create_dir(Path::new(dir)).await?;
        }
        // The bconds start the spec, which `rpmbuild-prepare` appends the package's spec to.
        if let Some(scope) = &self.cfg.variant_scope {
            env.write_bytes(
                &Path::new(STAGED).join(VARIANT_MACROS),
                scope.macros.as_bytes(),
            )
            .await?;
            env.write_bytes(
                &rpmbuild
                    .join("SPECS")
                    .join(format!("{}.spec", self.cfg.package.rpm_name)),
                scope.bconds.as_bytes(),
            )
            .await?;
        }

        for s in &self.package {
            stage_id(
                ctx,
                env,
                s.source.cached_unique_id(ctx).await?,
                Path::new("pkg"),
            )
            .await?;
        }
        for s in &self.files {
            stage_file(
                ctx,
                env,
                s.source.cached_unique_id(ctx).await?,
                Path::new("pkg"),
            )
            .await?;
        }
        // The vendored archives go next to the external files, as buildsys writes them.
        for bundle in transform_ids(ctx, &self.addr, &self.bundles).await? {
            stage_id(ctx, env, bundle, Path::new("pkg")).await?;
        }
        for dep in transform_ids(ctx, &self.addr, &self.depends).await? {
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
        for s in &self.sources {
            stage_id(
                ctx,
                env,
                s.source.cached_unique_id(ctx).await?,
                &rpmbuild.join("BUILD"),
            )
            .await?;
        }
        if let Some(vendored) = &self.vendored {
            for dep in transform_ids(ctx, &self.addr, std::slice::from_ref(vendored)).await? {
                stage_id(ctx, env, dep, &rpmbuild).await?;
            }
        }
        // Each module's `vendor/`, next to its `go.mod` in the sources tree.
        if let Some(vendored) = &self.go_vendored {
            for dep in transform_ids(ctx, &self.addr, std::slice::from_ref(vendored)).await? {
                stage_id(ctx, env, dep, &rpmbuild.join("BUILD/sources")).await?;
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
