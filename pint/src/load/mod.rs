//! Loading a project from disk into a [`ProjectModel`] (docs/pint/07).
//!
//! The `schema-version` of `Twoliter.toml` selects the loader: schema-version 1 and 2 projects
//! load through [`legacy`] (docs/pint/06), schema-version 3 through [`v3`].

pub mod legacy;
pub mod overrides;
pub mod v3;

use crate::model::ProjectModel;
use edo::context::Schema;
use serde::Deserialize;
use snafu::{OptionExt, ResultExt, Snafu};
use std::path::{Path, PathBuf};

pub const TWOLITER_TOML: &str = "Twoliter.toml";

#[derive(Debug, Snafu)]
#[snafu(visibility(pub(crate)))]
pub enum Error {
    #[snafu(display("no {TWOLITER_TOML} found in {}", root.display()))]
    NotProject { root: PathBuf },

    #[snafu(display(
        "found lowercase twoliter.toml in {}; pint reads `Twoliter.toml` with \
         `schema-version = 3`",
        root.display()
    ))]
    LowercaseProject { root: PathBuf },

    #[snafu(display("unable to resolve project root {}: {source}", root.display()))]
    Root {
        root: PathBuf,
        source: std::io::Error,
    },

    #[snafu(display("failed to read {}: {source}", path.display()))]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },

    #[snafu(display("failed to parse {}: {source}", path.display()))]
    Parse {
        path: PathBuf,
        source: toml::de::Error,
    },

    #[snafu(display("{}: `schema-version` is missing", path.display()))]
    MissingVersion { path: PathBuf },

    #[snafu(display(
        "{}: schema-version must be an integer, e.g. `schema-version = 3`, not {value}",
        path.display()
    ))]
    VersionNotInteger { path: PathBuf, value: String },

    #[snafu(display(
        "{}: unsupported schema-version {version}; supported versions are 1, 2 (legacy), and 3",
        path.display()
    ))]
    UnsupportedVersion { path: PathBuf, version: i64 },

    #[snafu(transparent)]
    V3 { source: v3::Error },

    #[snafu(transparent)]
    Legacy {
        #[snafu(source(from(legacy::Error, Box::new)))]
        source: Box<legacy::Error>,
    },
}

pub type Result<T> = std::result::Result<T, Error>;

/// Command-line inputs to loading.
#[derive(Debug, Clone, Default)]
pub struct LoadOptions {
    /// `--override <path>` files, applied after `Twoliter.override.toml`.
    pub overrides: Vec<PathBuf>,
    /// `--vendor <name>=<registry>` pairs, applied last.
    pub vendors: Vec<(String, String)>,
    /// Write nothing into the project: the legacy loader keeps no copy of the `cargo metadata`
    /// output in its state directory.
    pub read_only: bool,
}

/// A loaded project: its model, plus the `edo.toml` overlays to merge over the lowered schema.
#[derive(Debug, Clone)]
pub struct Project {
    pub model: ProjectModel,
    pub overlay: Schema,
    /// Warnings for the user. Loading runs before logging is set up, so the caller reports them.
    pub warnings: Vec<String>,
}

/// The schema-version of a project.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchemaVersion {
    Legacy(u32),
    V3,
}

#[derive(Deserialize)]
struct Probe {
    #[serde(rename = "schema-version")]
    version: Option<toml::Value>,
}

/// Whether `root` has an entry named exactly `name`. Unlike `root.join(name).is_file()`, this
/// does not match a differently cased name on a case-insensitive filesystem.
fn has_entry(root: &Path, name: &str) -> Result<bool> {
    let entries = std::fs::read_dir(root).context(ReadSnafu { path: root })?;
    for entry in entries {
        let entry = entry.context(ReadSnafu { path: root })?;
        if entry.file_name() == name {
            return Ok(entry.path().is_file());
        }
    }
    Ok(false)
}

/// Reads the schema-version of `Twoliter.toml` in `root`.
pub fn probe(root: &Path) -> Result<SchemaVersion> {
    let path = root.join(TWOLITER_TOML);
    if !root.is_dir() {
        return NotProjectSnafu { root }.fail();
    }
    if !has_entry(root, TWOLITER_TOML)? {
        return if has_entry(root, "twoliter.toml")? {
            LowercaseProjectSnafu { root }.fail()
        } else {
            NotProjectSnafu { root }.fail()
        };
    }
    let body = std::fs::read_to_string(&path).context(ReadSnafu { path: &path })?;
    let probe: Probe = toml::from_str(&body).context(ParseSnafu { path: &path })?;
    match probe.version.context(MissingVersionSnafu { path: &path })? {
        toml::Value::Integer(3) => Ok(SchemaVersion::V3),
        toml::Value::Integer(version @ (1 | 2)) => Ok(SchemaVersion::Legacy(version as u32)),
        toml::Value::Integer(version) => UnsupportedVersionSnafu { path, version }.fail(),
        toml::Value::String(s) => VersionNotIntegerSnafu {
            path,
            value: format!("\"{s}\""),
        }
        .fail(),
        other => VersionNotIntegerSnafu {
            path,
            value: other.to_string(),
        }
        .fail(),
    }
}

/// Loads the project rooted at `root`.
pub fn load(root: &Path, options: &LoadOptions) -> Result<Project> {
    let root = std::path::absolute(root).context(RootSnafu { root })?;
    match probe(&root)? {
        SchemaVersion::V3 => Ok(v3::load(&root, options)?),
        SchemaVersion::Legacy(_) => Ok(legacy::load(&root, options)?),
    }
}

#[cfg(test)]
mod test {
    use super::*;

    fn project(body: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(TWOLITER_TOML), body).unwrap();
        dir
    }

    #[test]
    fn probe_detects_versions() {
        let dir = project("schema-version = 3\n");
        assert_eq!(probe(dir.path()).unwrap(), SchemaVersion::V3);
        let dir = project("schema-version = 2\n");
        assert_eq!(probe(dir.path()).unwrap(), SchemaVersion::Legacy(2));
    }

    #[test]
    fn string_version_is_rejected() {
        let dir = project("schema-version = \"3\"\n");
        let msg = probe(dir.path()).unwrap_err().to_string();
        assert!(msg.contains("schema-version must be an integer"), "{msg}");
    }

    #[test]
    fn unknown_and_missing_versions_are_rejected() {
        let dir = project("schema-version = 4\n");
        let msg = probe(dir.path()).unwrap_err().to_string();
        assert!(
            msg.contains("supported versions are 1, 2 (legacy), and 3"),
            "{msg}"
        );
        let dir = project("release-version = \"1.0.0\"\n");
        assert!(matches!(
            probe(dir.path()).unwrap_err(),
            Error::MissingVersion { .. }
        ));
    }

    #[test]
    fn lowercase_file_is_not_accepted() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("twoliter.toml"), "schema-version = 3\n").unwrap();
        assert!(matches!(
            probe(dir.path()).unwrap_err(),
            Error::LowercaseProject { .. }
        ));
        let empty = tempfile::tempdir().unwrap();
        assert!(matches!(
            probe(empty.path()).unwrap_err(),
            Error::NotProject { .. }
        ));
    }
}
