//! Setting up the edo context a command runs in.

use super::{Args, EdoSnafu, variables};
use crate::error::{LowerSnafu, ValidationSnafu};
use crate::load::legacy::lock::TwoliterLockStore;
use crate::load::load;
use crate::load::v3::EDO_LOCK;
use crate::model::{Origin, ProjectModel, ValidateOptions};
use edo::context::{
    Addr, Context, Element, EventLog, FileLockStore, LockMode, LockStore, LogVerbosity, Project,
    ProjectOptions, Schema,
};
use snafu::ResultExt;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The edo storage directory of a v3 project, relative to its root.
pub const STORAGE: &str = ".edo";
/// The default edo storage directory of `model`.
pub fn default_storage(model: &ProjectModel) -> PathBuf {
    match model.origin {
        Origin::V3 => model.path(STORAGE),
        Origin::Legacy { .. } => model.path(crate::load::legacy::STATE_DIR),
    }
}

/// A validated project lowered to edo, with its `edo.toml` overlays merged on top.
pub(super) struct Lowered {
    pub model: ProjectModel,
    pub schema: Schema,
    /// Warnings from loading, which the caller reports once logging is set up.
    pub warnings: Vec<String>,
}

/// Loads and validates the project, and lowers it with its `edo.toml` overlays merged on top.
/// `extra` are the target's `-a` arguments, some of which lowering reads.
pub(super) fn schema(
    args: &Args,
    require_lock: bool,
    extra: &[(String, String)],
) -> crate::Result<Lowered> {
    let project = load(&args.root()?, &args.load_options())?;
    project
        .model
        .validate(ValidateOptions { require_lock })
        .context(ValidationSnafu)?;
    let extra: std::collections::HashMap<String, String> = extra.iter().cloned().collect();
    let mut options = crate::lower::Options::new(&project.model, &extra);
    let target = match &args.command {
        super::Command::Build(b) => Some(&b.target),
        super::Command::Export(e) => Some(&e.target),
        _ => None,
    };
    if let Some(super::BuildTarget::Repack(r)) = target
        && let Some(dir) = &r.input_dir
    {
        let dir = std::path::absolute(dir).context(super::CurrentDirSnafu)?;
        options.repack_inputs.insert(r.target.name.clone(), dir);
    }
    let mut schema = crate::lower::to_edo_with(&project.model, &options).context(LowerSnafu)?;
    schema.merge(&project.overlay);
    schema.propagate();
    Ok(Lowered {
        model: project.model,
        schema,
        warnings: project.warnings,
    })
}

fn event_log(args: &Args, storage: &Path) -> EventLog {
    match args.event_log.as_str() {
        s if s.eq_ignore_ascii_case("none") => EventLog::Disabled,
        "default" => EventLog::Path(storage.join("events.jsonl")),
        path => EventLog::Path(PathBuf::from(path)),
    }
}

fn verbosity(args: &Args) -> LogVerbosity {
    if args.trace {
        LogVerbosity::Trace
    } else if args.debug {
        LogVerbosity::Debug
    } else {
        LogVerbosity::Info
    }
}

/// The edo storage directory `args` select for `model`.
pub(super) fn storage(args: &Args, model: &ProjectModel) -> PathBuf {
    args.storage
        .clone()
        .unwrap_or_else(|| default_storage(model))
}

/// Installs the logging a context would, for host commands that need no context. The `log`
/// records of the libraries they call (pubsys, pubsys-setup) go to it too.
pub(super) async fn init_logging(args: &Args, model: &ProjectModel) -> crate::Result<()> {
    let storage = storage(args, model);
    edo::context::LogManager::init(
        storage.join("logs"),
        verbosity(args),
        event_log(args, &storage),
    )
    .await
    .map_err(Box::new)
    .context(EdoSnafu)?;
    Ok(())
}

/// Creates the edo context for building `target`, with pint's components registered and the
/// project loaded under the lock `mode`: `Locked` for builds, `Update` for `pint update`.
pub(super) async fn create_context(
    args: &Args,
    target: &str,
    extra: Vec<(String, String)>,
    mode: LockMode,
) -> crate::Result<(Context, ProjectModel)> {
    let Lowered {
        model,
        schema,
        warnings,
    } = schema(args, mode != LockMode::Update, &extra)?;
    let storage = storage(args, &model);
    let verbosity = verbosity(args);
    let variables = variables(args, extra, &model.root);
    let ctx = Context::init(
        Some(storage.clone()),
        args.config.clone(),
        variables.clone(),
        verbosity,
        event_log(args, &storage),
    )
    .await
    .map_err(Box::new)
    .context(EdoSnafu)?;
    // Only the variable names: the header is persisted and values may be secret.
    let arg_keys: Vec<&String> = variables.keys().collect();
    edo::header!(
        tool = "pint",
        version = env!("CARGO_PKG_VERSION"),
        target = target,
        arg_keys = arg_keys
    );
    for warning in &warnings {
        tracing::warn!("{warning}");
    }
    crate::register(&ctx);
    let farm = Element::builder()
        .kind("local")
        .addr(
            Addr::parse("//default")
                .map_err(Box::new)
                .context(EdoSnafu)?,
        )
        .config(BTreeMap::default())
        .build();
    ctx.add_farm(&farm)
        .await
        .map_err(Box::new)
        .context(EdoSnafu)?;

    let mut project = Project::new(&model.root);
    project.schema_mut().merge(&schema);
    let (mode, store): (LockMode, Arc<dyn LockStore>) = match model.origin {
        // `Update` resolves afresh and only stores on success, so a failed update leaves the
        // existing lock untouched.
        Origin::V3 => (mode, Arc::new(FileLockStore::new(model.path(EDO_LOCK)))),
        // edo never resolves a legacy project: `pint update` writes Twoliter.lock instead.
        Origin::Legacy { .. } => {
            let digest = project
                .requirements_digest()
                .map_err(Box::new)
                .context(EdoSnafu)?;
            (
                LockMode::Frozen,
                Arc::new(TwoliterLockStore::new(&model, digest)),
            )
        }
    };
    project
        .build_with(
            &ctx,
            ProjectOptions {
                mode,
                store: Some(store),
            },
        )
        .await
        .map_err(Box::new)
        .context(EdoSnafu)?;
    Ok((ctx, model))
}

#[cfg(test)]
mod test {
    use super::*;
    use clap::Parser;

    /// `Update` stores only after resolving, so an unreachable registry leaves the lock alone.
    #[tokio::test]
    async fn failed_update_keeps_the_lock() {
        let (dir, root) = crate::test_util::project_copy("v3-local-kit");
        let lock = root.join(EDO_LOCK);
        let sentinel = r#"{"digest":"sentinel","refs":{}}"#;
        std::fs::write(&lock, sentinel).unwrap();
        let storage = dir.path().join("storage");
        let args = Args::try_parse_from([
            "pint".as_ref(),
            "--project".as_ref(),
            root.as_os_str(),
            "--storage".as_ref(),
            storage.as_os_str(),
            "--event-log".as_ref(),
            "none".as_ref(),
            "--vendor".as_ref(),
            "bottlerocket=127.0.0.1:1/unreachable".as_ref(),
            "update".as_ref(),
        ] as [&std::ffi::OsStr; 10])
        .unwrap();
        let result = create_context(&args, "<update>", Vec::new(), LockMode::Update).await;
        let err = result
            .err()
            .expect("update against an unreachable registry succeeded");
        assert!(err.to_string().contains("oci registry"), "{err}");
        assert_eq!(std::fs::read_to_string(&lock).unwrap(), sentinel);
    }
}

#[cfg(test)]
mod legacy_test {
    use super::*;
    use clap::Parser;

    fn args(root: &Path, storage: &Path) -> Args {
        Args::try_parse_from([
            "pint".as_ref(),
            "--project".as_ref(),
            root.as_os_str(),
            "--storage".as_ref(),
            storage.as_os_str(),
            "--event-log".as_ref(),
            "none".as_ref(),
            "update".as_ref(),
        ] as [&std::ffi::OsStr; 8])
        .unwrap()
    }

    /// A legacy project reuses its translated Twoliter.lock without resolving or storing.
    #[tokio::test]
    async fn legacy_context_reuses_twoliter_lock() {
        let (dir, root) = crate::test_util::project_copy("local-kit");
        let lock = std::fs::read(root.join(crate::load::v3::TWOLITER_LOCK)).unwrap();
        let (ctx, _) = create_context(
            &args(&root, &dir.path().join("storage")),
            "<test>",
            Vec::new(),
            LockMode::Locked,
        )
        .await
        .unwrap();
        let resolved = ctx.resolved_lock().unwrap();
        let sdk = &resolved.content()[&Addr::parse("//bottlerocket-sdk").unwrap()];
        assert_eq!(sdk.kind, "twoliter-image");
        assert!(!root.join(EDO_LOCK).exists());
        assert_eq!(
            std::fs::read(root.join(crate::load::v3::TWOLITER_LOCK)).unwrap(),
            lock
        );
    }

    /// Without `--storage`, edo's storage goes to `build/pint/`.
    #[tokio::test]
    async fn legacy_state_defaults_to_build_pint() {
        let (_dir, root) = crate::test_util::project_copy("local-kit");
        let args = Args::try_parse_from([
            "pint".as_ref(),
            "--project".as_ref(),
            root.as_os_str(),
            "update".as_ref(),
        ] as [&std::ffi::OsStr; 4])
        .unwrap();
        create_context(&args, "<test>", Vec::new(), LockMode::Locked)
            .await
            .unwrap();
        // The event log is process-wide, so only the storage itself is checked.
        let state: Vec<_> = std::fs::read_dir(root.join("build/pint"))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .filter(|name| name != "cargo-metadata.json")
            .collect();
        assert!(!state.is_empty(), "edo storage is not under build/pint");
        assert!(!root.join(STORAGE).exists());
        let build: Vec<_> = std::fs::read_dir(root.join("build"))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(build, ["pint"]);
    }

    /// A migrated project's edo.lock.json carries the requirements digest, so it builds locked.
    #[tokio::test]
    async fn migrated_lock_is_fresh() {
        let (dir, root) = crate::test_util::project_copy("local-kit");
        let model = load(&root, &Default::default()).unwrap().model;
        let out = dir.path().join("migrated");
        crate::migrate::write_v3(&model, &out).unwrap();
        let (ctx, _) = create_context(
            &args(&out, &dir.path().join("storage")),
            "<test>",
            Vec::new(),
            LockMode::Locked,
        )
        .await
        .unwrap();
        let resolved = ctx.resolved_lock().unwrap();
        assert!(
            resolved
                .content()
                .contains_key(&Addr::parse("//bottlerocket-sdk").unwrap())
        );
    }

    #[tokio::test]
    async fn legacy_context_without_lock_asks_for_pint_update() {
        let (dir, root) = crate::test_util::project_copy("project1");
        let err = create_context(
            &args(&root, &dir.path().join("storage")),
            "<test>",
            Vec::new(),
            LockMode::Locked,
        )
        .await
        .err()
        .expect("an unlocked legacy project has no context");
        let msg = err.to_string();
        assert!(msg.contains("Twoliter.lock"), "{msg}");
        assert!(msg.contains("pint update"), "{msg}");
    }
}
