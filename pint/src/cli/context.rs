//! Setting up the edo context a command runs in.

use super::{Args, EdoSnafu, variables};
use crate::error::{LowerSnafu, ValidationSnafu};
use crate::load::load;
use crate::load::v3::EDO_LOCK;
use crate::model::{ProjectModel, ValidateOptions};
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

/// A validated project lowered to edo, with its `edo.toml` overlays merged on top.
pub(super) struct Lowered {
    pub model: ProjectModel,
    pub schema: Schema,
    /// Warnings from loading, which the caller reports once logging is set up.
    pub warnings: Vec<String>,
}

/// Loads and validates the project, and lowers it with its `edo.toml` overlays merged on top.
pub(super) fn schema(args: &Args, require_lock: bool) -> crate::Result<Lowered> {
    let project = load(&args.root()?, &args.load_options())?;
    project
        .model
        .validate(ValidateOptions { require_lock })
        .context(ValidationSnafu)?;
    let mut schema = crate::lower::to_edo(&project.model).context(LowerSnafu)?;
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

/// Creates the edo context for building `target`, with pint's components registered and the
/// project loaded under the lock `mode`: `Locked` for builds, `Update` for `pint update`.
pub(super) async fn create_context(
    args: &Args,
    target: &str,
    extra: Vec<(String, String)>,
    mode: LockMode,
) -> crate::Result<Context> {
    let Lowered {
        model,
        schema,
        warnings,
    } = schema(args, mode != LockMode::Update)?;
    let storage = args
        .storage
        .clone()
        .unwrap_or_else(|| model.root.join(STORAGE));
    let verbosity = if args.trace {
        LogVerbosity::Trace
    } else if args.debug {
        LogVerbosity::Debug
    } else {
        LogVerbosity::Info
    };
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
    // `Update` resolves afresh and only stores on success, so a failed update leaves the
    // existing lock untouched.
    let store: Arc<dyn LockStore> = Arc::new(FileLockStore::new(model.path(EDO_LOCK)));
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
    Ok(ctx)
}

#[cfg(test)]
mod test {
    use super::*;
    use clap::Parser;

    fn copy_dir(from: &Path, to: &Path) {
        std::fs::create_dir_all(to).unwrap();
        for entry in std::fs::read_dir(from).unwrap() {
            let entry = entry.unwrap();
            let target = to.join(entry.file_name());
            if entry.file_type().unwrap().is_dir() {
                copy_dir(&entry.path(), &target);
            } else {
                std::fs::copy(entry.path(), target).unwrap();
            }
        }
    }

    /// `Update` stores only after resolving, so an unreachable registry leaves the lock alone.
    #[tokio::test]
    async fn failed_update_keeps_the_lock() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("project");
        copy_dir(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/projects/v3-local-kit"),
            &root,
        );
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
