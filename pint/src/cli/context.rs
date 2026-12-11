//! Setting up the edo context a command runs in.

use super::{Args, EdoSnafu, LockSnafu, variables};
use crate::error::{LowerSnafu, ValidationSnafu};
use crate::load::load;
use crate::load::v3::EDO_LOCK;
use crate::model::{ProjectModel, ValidateOptions};
use edo::context::{Addr, Context, Element, EventLog, LogVerbosity, Project, Schema};
use snafu::{IntoError, ResultExt};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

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
/// project loaded. `locked` requires the lock to match; `pint update` resolves afresh instead.
pub(super) async fn create_context(
    args: &Args,
    target: &str,
    extra: Vec<(String, String)>,
    locked: bool,
) -> crate::Result<Context> {
    let Lowered {
        model,
        schema,
        warnings,
    } = schema(args, locked)?;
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
    // edo reuses a lock whose requirements match, which would leave `pint update` with the
    // digests it already had. Without one it resolves afresh and writes a new lock; the old
    // one is put back if that fails.
    let lock = model.path(EDO_LOCK);
    let previous = if locked {
        None
    } else {
        match std::fs::read(&lock) {
            Ok(bytes) => {
                std::fs::remove_file(&lock).context(LockSnafu { path: &lock })?;
                Some(bytes)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(source) => return Err(LockSnafu { path: &lock }.into_error(source).into()),
        }
    };
    let built = project.build(&ctx, locked).await;
    if let (Err(_), Some(bytes)) = (&built, previous) {
        std::fs::write(&lock, bytes).context(LockSnafu { path: &lock })?;
    }
    built.map_err(Box::new).context(EdoSnafu)?;
    Ok(ctx)
}
