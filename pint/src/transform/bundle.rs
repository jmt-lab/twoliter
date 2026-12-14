//! The `bundle-modules` transform: vendors the Go modules or crates of one external file
//! (`//packages/<p>/bundle/<file>`, docs/pint/08 "Module bundling").
//!
//! Runs `vendor-go-modules` / `vendor-cargo-modules`, the scripts buildsys runs through
//! `docker-go` / `docker-cargo`, in the network-enabled SDK environment. The artifact holds the
//! vendored archive (`bundled-<file>` unless `bundle-output-path` says otherwise) at its path in
//! the package directory, which the `rpm` transform stages next to the external file.
//!
//! Its unique-id covers the external file (its sha512 and bundle options) and the scripts, but
//! not what the network served, which matches twoliter's trust model.
//!
//! Workspace layout:
//!
//! | Path | Contents |
//! |---|---|
//! | `bin/` | the scripts |
//! | `work/` | the external file, where the vendoring runs |
//! | `output/` | the vendored archive |

use super::{
    BIN, Result, ScopedSource, Step, UniqueId, addr, cache_sources, config, needs_fetch, run_step,
    save_dir, stage_file, stage_scripts, status, target_arch,
};
use crate::lower::wire::BundleConfig;
use async_trait::async_trait;
use build_scripts::{Script, VENDOR_CARGO_MODULES, VENDOR_GO_MODULES};
use buildsys::manifest::{BundleModule, SupportedArch};
use edo::context::{Addr, Context, Element, FromElement, Handle, Log};
use edo::environment::Environment;
use edo::storage::{Artifact, Id};
use edo::transform::{TransformImpl, TransformResult, TransformStatus};
use std::collections::BTreeMap;
use std::path::Path;

pub const SCRIPTS: &[Script] = &[VENDOR_CARGO_MODULES, VENDOR_GO_MODULES];

const WORK: &str = "work";
const OUTPUT: &str = "output";

/// The Go and proxy variables `docker-go` and `docker-cargo` pass through from the host. They
/// pick where modules come from, not what they are, so they are not part of the unique-id.
const PASSTHROUGH: &[&str] = &[
    "GOPROXY",
    "GONOPROXY",
    "GOPRIVATE",
    "GOSUMDB",
    "http_proxy",
    "https_proxy",
    "no_proxy",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "NO_PROXY",
];

pub struct BundleTransform {
    addr: Addr,
    environment: Addr,
    cfg: BundleConfig,
    arch: SupportedArch,
    file: Vec<ScopedSource>,
}

#[async_trait]
impl FromElement for BundleTransform {
    type Error = super::Error;

    async fn new(element: &Element, ctx: &Context) -> Result<Self> {
        let cfg: BundleConfig = config(element)?;
        let arch = target_arch(ctx.args())?;
        Ok(Self {
            addr: element.addr.clone(),
            environment: element
                .environment
                .clone()
                .map_or_else(|| addr(crate::lower::SDK_OPEN), Ok)?,
            arch,
            file: super::scope_sources(element, ctx, "file", arch).await?,
            cfg,
        })
    }
}

/// The script that vendors `module`.
fn script(module: BundleModule) -> Script {
    match module {
        BundleModule::Go => VENDOR_GO_MODULES,
        BundleModule::Rust => VENDOR_CARGO_MODULES,
    }
}

/// One step per bundled module kind, in order, as buildsys runs them.
pub(crate) fn steps(cfg: &BundleConfig) -> Vec<Step> {
    let module_dir = cfg.file.bundle_root_path.clone().unwrap_or_default();
    cfg.file
        .bundle_modules
        .iter()
        .flatten()
        .map(|module| Step {
            script: script(*module),
            args: vec![
                format!("--archive={}", cfg.file_name.display()),
                format!("--module-dir={}", module_dir.display()),
                format!("--output={}", cfg.output.display()),
            ],
            dir: WORK,
            root: true,
        })
        .collect()
}

/// The caches the scripts use, under the workspace `home`, as `docker-go` and `docker-cargo`
/// set them up.
pub(crate) fn vars(home: &Path) -> BTreeMap<String, String> {
    BTreeMap::from([
        ("GOPATH".into(), home.join("go").display().to_string()),
        ("GOCACHE".into(), "/tmp/.cache".into()),
        (
            "CARGO_HOME".into(),
            home.join("cargo").display().to_string(),
        ),
        ("CARGO_TARGET_DIR".into(), "/tmp/.cache".into()),
    ])
}

impl BundleTransform {
    fn sources(&self) -> Vec<&ScopedSource> {
        self.file.iter().collect()
    }

    async fn run(&self, log: &Log, ctx: &Handle, env: &Environment) -> TransformResult<Artifact> {
        let id = self.get_unique_id(ctx).await?;
        let home = env.expand(Path::new("")).await?;
        let mut vars = vars(&home);
        for name in PASSTHROUGH {
            if let Ok(value) = std::env::var(name) {
                vars.insert(name.to_string(), value);
            }
        }
        // The scripts write `--output` as given, so a nested `bundle-output-path` needs its
        // directory first.
        if let Some(parent) = Path::new(WORK).join(&self.cfg.output).parent() {
            env.create_dir(parent).await?;
        }
        for step in steps(&self.cfg) {
            run_step(log, &id, env, &self.addr, &home, &step, &vars).await?;
        }
        let output = Path::new(OUTPUT).join(&self.cfg.output);
        if let Some(parent) = output.parent() {
            env.create_dir(parent).await?;
        }
        let collect = format!(
            "mv {} {}",
            edo::environment::shell_quote_path(&Path::new(WORK).join(&self.cfg.output)),
            edo::environment::shell_quote_path(&output)
        );
        snafu::ensure!(
            env.execute(log, &id, Path::new("."), &collect).await?,
            super::StageSnafu {
                addr: self.addr.clone(),
                command: collect,
            }
        );
        save_dir(ctx, env, &id, Path::new(OUTPUT), self.arch, None).await
    }
}

#[async_trait]
impl TransformImpl for BundleTransform {
    async fn environment(&self) -> TransformResult<Addr> {
        Ok(self.environment.clone())
    }

    async fn get_unique_id(&self, ctx: &Handle) -> TransformResult<Id> {
        let mut id = UniqueId::new(&self.addr, &self.cfg)?;
        id.scripts(SCRIPTS).steps(&steps(&self.cfg));
        for s in &self.file {
            id.id(&s.source.cached_unique_id(ctx).await?);
        }
        Ok(id.build(self.addr.to_id(), self.arch))
    }

    async fn depends(&self) -> TransformResult<Vec<Addr>> {
        Ok(Vec::new())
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
        env.create_dir(Path::new(OUTPUT)).await?;
        for s in &self.file {
            stage_file(
                ctx,
                env,
                s.source.cached_unique_id(ctx).await?,
                Path::new(WORK),
            )
            .await?;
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
        env.shell(Path::new(WORK))?;
        Ok(())
    }
}
