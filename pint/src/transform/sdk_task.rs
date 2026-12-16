//! The `sdk-task` transform: one build-scripts script run in the SDK, for the project tasks that
//! build nothing but need the SDK's tools, such as `cargo deny` (`pint check licenses`) and
//! `bootconfig` (`pint boot-config`). It runs in the isolated SDK, without network, unless its
//! element names another environment: Go vendoring (`pint fetch --vendored`) runs in the
//! network-enabled one.
//!
//! Workspace layout: `bin/` (the script), `inputs/` (the sources of the `inputs` scope, each at
//! its `out`), the artifacts of [`SdkTaskConfig::stage`], and `output/`, which is saved.

use super::{
    BIN, ID_HOME, Result, Step, UniqueId, addr, cache_sources, config, needs_fetch, run_step,
    save_dir, stage_id, stage_scripts, status, target_arch, transform_ids,
};
use super::{InvalidSnafu, ScopedSource};
use async_trait::async_trait;
use build_scripts::Script;
use buildsys::manifest::SupportedArch;
use edo::context::{Addr, Context, Element, FromElement, Handle, Log};
use edo::environment::Environment;
use edo::storage::{Artifact, Id};
use edo::transform::{TransformImpl, TransformResult, TransformStatus};
use serde::{Deserialize, Serialize};
use snafu::OptionExt;
use std::collections::BTreeMap;
use std::path::Path;

/// Where the sources of the `inputs` scope are staged.
pub const INPUTS: &str = "inputs";
/// The directory saved as the artifact.
pub const OUTPUT: &str = "output";
/// Replaced by the workspace in [`SdkTaskConfig::args`] and [`SdkTaskConfig::env`].
pub const HOME: &str = "{home}";

/// What an `sdk-task` element runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SdkTaskConfig {
    /// The build-scripts script, by name.
    pub script: String,
    /// The script's arguments.
    pub args: Vec<String>,
    /// More arguments, each added when the context argument it is keyed by is `true`.
    #[serde(default)]
    pub flags: BTreeMap<String, String>,
    /// Environment variables for the script.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Transforms whose artifacts are staged, by address, into these workspace directories.
    #[serde(default)]
    pub stage: BTreeMap<String, String>,
}

pub struct SdkTaskTransform {
    addr: Addr,
    environment: Addr,
    cfg: SdkTaskConfig,
    script: Script,
    /// The flags whose context arguments are set.
    flags: Vec<String>,
    arch: SupportedArch,
    inputs: Vec<ScopedSource>,
    /// The resolved SDK, which the task runs in: only its id is used.
    sdk: Vec<ScopedSource>,
    stage: Vec<(Addr, String)>,
}

#[async_trait]
impl FromElement for SdkTaskTransform {
    type Error = super::Error;

    async fn new(element: &Element, ctx: &Context) -> Result<Self> {
        let cfg: SdkTaskConfig = config(element)?;
        let arch = target_arch(ctx.args())?;
        let script = *(build_scripts::all().iter())
            .find(|s| s.name == cfg.script)
            .with_context(|| InvalidSnafu {
                addr: element.addr.clone(),
                message: format!("no build script named `{}`", cfg.script),
            })?;
        let flags = (cfg.flags.iter())
            .filter(|(arg, _)| ctx.args().get(*arg).is_some_and(|v| v == "true"))
            .map(|(_, flag)| flag.clone())
            .collect();
        let stage = (cfg.stage.iter())
            .map(|(at, dir)| Ok((addr(at)?, dir.clone())))
            .collect::<Result<_>>()?;
        Ok(Self {
            addr: element.addr.clone(),
            environment: element
                .environment
                .clone()
                .map_or_else(|| addr(crate::lower::SDK_ISOLATED), Ok)?,
            script,
            flags,
            arch,
            inputs: super::scope_sources(element, ctx, "inputs", arch).await?,
            sdk: super::scope_sources(element, ctx, "sdk", arch).await?,
            stage,
            cfg,
        })
    }
}

fn expand(value: &str, home: &Path) -> String {
    value.replace(HOME, &home.display().to_string())
}

impl SdkTaskTransform {
    /// The step, with `home` as the workspace.
    fn steps(&self, home: &Path) -> Vec<Step> {
        let args = (self.cfg.args.iter().chain(&self.flags))
            .map(|a| expand(a, home))
            .collect();
        vec![Step::builder(self.script, args, ".")]
    }

    fn sources(&self) -> Vec<&ScopedSource> {
        self.inputs.iter().collect()
    }

    async fn run(&self, log: &Log, ctx: &Handle, env: &Environment) -> TransformResult<Artifact> {
        let id = self.get_unique_id(ctx).await?;
        let home = env.expand(Path::new("")).await?;
        let vars: BTreeMap<String, String> = (self.cfg.env.iter())
            .map(|(k, v)| (k.clone(), expand(v, &home)))
            .collect();
        for step in self.steps(&home) {
            run_step(log, &id, env, &self.addr, &home, &step, &vars).await?;
        }
        save_dir(ctx, env, &id, Path::new(OUTPUT), self.arch, None).await
    }
}

#[async_trait]
impl TransformImpl for SdkTaskTransform {
    async fn environment(&self) -> TransformResult<Addr> {
        Ok(self.environment.clone())
    }

    async fn get_unique_id(&self, ctx: &Handle) -> TransformResult<Id> {
        let mut id = UniqueId::new(&self.addr, &self.cfg)?;
        id.scripts(&[self.script])
            .steps(&self.steps(Path::new(ID_HOME)))
            .bytes("flags", self.flags.join("\0"));
        let staged: Vec<Addr> = self.stage.iter().map(|(a, _)| a.clone()).collect();
        for dep in transform_ids(ctx, &self.addr, &staged).await? {
            id.id(&dep);
        }
        for s in self.inputs.iter().chain(&self.sdk) {
            id.id(&s.source.cached_unique_id(ctx).await?);
        }
        let name = self.addr.to_id().replace('/', "-");
        Ok(id.build(name, self.arch))
    }

    async fn depends(&self) -> TransformResult<Vec<Addr>> {
        Ok(self.stage.iter().map(|(a, _)| a.clone()).collect())
    }

    async fn needs_prepare(&self, ctx: &Handle) -> TransformResult<bool> {
        let all: Vec<&ScopedSource> = self.inputs.iter().chain(&self.sdk).collect();
        needs_fetch(&all, ctx).await
    }

    async fn prepare(&self, log: &Log, ctx: &Handle) -> TransformResult<()> {
        let all: Vec<&ScopedSource> = self.inputs.iter().chain(&self.sdk).collect();
        cache_sources(&all, log, ctx).await
    }

    async fn stage(&self, log: &Log, ctx: &Handle, env: &Environment) -> TransformResult<()> {
        let id = self.get_unique_id(ctx).await?;
        stage_scripts(log, &id, env, &self.addr, Path::new(BIN), &[self.script]).await?;
        env.create_dir(Path::new(OUTPUT)).await?;
        for s in self.sources() {
            stage_id(
                ctx,
                env,
                s.source.cached_unique_id(ctx).await?,
                Path::new(INPUTS),
            )
            .await?;
        }
        for (at, dir) in &self.stage {
            for dep in transform_ids(ctx, &self.addr, std::slice::from_ref(at)).await? {
                stage_id(ctx, env, dep, Path::new(dir)).await?;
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

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn expands_home() {
        assert_eq!(
            expand("--sources-dir={home}/inputs/sources", Path::new("/w")),
            "--sources-dir=/w/inputs/sources"
        );
    }
}
