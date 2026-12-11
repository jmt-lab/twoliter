//! Staging the pint binary into build containers for transforms with `needs_tools`.
//!
//! The binary is bind-mounted read-only at [`MOUNT_POINT`] through edo's host-mount API, or, when
//! `PINT_TOOLS_STAGING=copy` is set, copied into the staged `bin/` directory. Either way,
//! `bin/<tool>` symlinks point at it, so scripts find tools with `${0%/*}/<tool>`.

use edo::context::Log;
use edo::environment::{Attachment, Environment, Mount};
use edo::storage::Id;
use object::elf;
use object::read::elf::{FileHeader, ProgramHeader};
use snafu::{ResultExt, Snafu, ensure};
use std::path::{Path, PathBuf};

/// Where the pint binary is mounted inside the container.
pub const MOUNT_POINT: &str = "/opt/pint/bin/pint";
/// Overrides the binary to stage, e.g. a static build when pint itself is dynamic.
pub const BINARY_ENV: &str = "PINT_TOOLS_BINARY";
/// Set to `copy` to copy the binary instead of bind-mounting it.
pub const STAGING_ENV: &str = "PINT_TOOLS_STAGING";

#[derive(Debug, Snafu)]
#[snafu(visibility(pub(crate)))]
pub enum Error {
    #[snafu(display("unable to locate the pint executable: {source}"))]
    CurrentExe { source: std::io::Error },

    #[snafu(display("unable to read tools binary '{}': {source}", path.display()))]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },

    #[snafu(display("tools binary '{}' is not a 64-bit ELF executable: {reason}", path.display()))]
    NotElf { path: PathBuf, reason: String },

    #[snafu(display(
        "tools binary '{}' is dynamically linked (it has a PT_INTERP program header), so it \
         cannot run inside the SDK container. Build pint with \
         `--target <arch>-unknown-linux-musl`, or set {BINARY_ENV} to a static build.",
        path.display()
    ))]
    Dynamic { path: PathBuf },

    #[snafu(display("failed to stage tools into the build environment: {source}"))]
    Environment {
        source: edo::environment::EnvironmentError,
    },

    #[snafu(display("failed to link '{tool}' to the pint binary"))]
    Link { tool: String },
}

pub type Result<T> = std::result::Result<T, Error>;

/// How the binary reaches the container.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Read-only bind mount at [`MOUNT_POINT`].
    Mount,
    /// Copy into `bin/pint`.
    Copy,
}

impl Mode {
    fn from_env() -> Self {
        match std::env::var(STAGING_ENV) {
            Ok(v) if v.eq_ignore_ascii_case("copy") => Mode::Copy,
            _ => Mode::Mount,
        }
    }
}

/// The resolved and preflighted tools binary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolsBinary {
    path: PathBuf,
    mode: Mode,
}

impl ToolsBinary {
    /// Resolves `$PINT_TOOLS_BINARY` or the current executable, and checks that it is static.
    pub fn resolve() -> Result<Self> {
        let path = match std::env::var_os(BINARY_ENV) {
            Some(path) if !path.is_empty() => PathBuf::from(path),
            _ => std::env::current_exe().context(CurrentExeSnafu)?,
        };
        Self::new(path, Mode::from_env())
    }

    /// Uses `path` after checking that it is a static executable.
    pub fn new(path: PathBuf, mode: Mode) -> Result<Self> {
        check_static(&path)?;
        Ok(Self { path, mode })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// The attachments a transform returns from `TransformImpl::attachments`.
    pub fn attachments(&self) -> Vec<Attachment> {
        match self.mode {
            Mode::Mount => vec![Attachment::Mount(Mount {
                source: self.path.clone(),
                target: PathBuf::from(MOUNT_POINT),
            })],
            Mode::Copy => Vec::new(),
        }
    }

    /// Links every registered tool into `bin_dir` (relative to the environment root), copying
    /// the binary there first in [`Mode::Copy`].
    pub async fn stage(&self, log: &Log, id: &Id, env: &Environment, bin_dir: &Path) -> Result<()> {
        let target = match self.mode {
            Mode::Mount => MOUNT_POINT.to_string(),
            Mode::Copy => {
                let bytes = tokio::fs::read(&self.path).await.context(ReadSnafu {
                    path: self.path.clone(),
                })?;
                env.write_bytes(&bin_dir.join("pint"), &bytes)
                    .await
                    .context(EnvironmentSnafu)?;
                ensure!(
                    env.execute(log, id, bin_dir, "chmod 0755 pint")
                        .await
                        .context(EnvironmentSnafu)?,
                    LinkSnafu { tool: "pint" }
                );
                "pint".to_string()
            }
        };
        for tool in super::all() {
            let cmd = format!("ln -sfn {target} {}", tool.name);
            ensure!(
                env.execute(log, id, bin_dir, &cmd)
                    .await
                    .context(EnvironmentSnafu)?,
                LinkSnafu { tool: tool.name }
            );
        }
        Ok(())
    }
}

/// Fails unless `path` is a 64-bit ELF without a `PT_INTERP` program header.
pub fn check_static(path: &Path) -> Result<()> {
    let data = std::fs::read(path).context(ReadSnafu { path })?;
    let not_elf = |reason: String| Error::NotElf {
        path: path.to_path_buf(),
        reason,
    };
    let header = elf::FileHeader64::<object::Endianness>::parse(&*data)
        .map_err(|e| not_elf(e.to_string()))?;
    let endian = header.endian().map_err(|e| not_elf(e.to_string()))?;
    let segments = header
        .program_headers(endian, &*data)
        .map_err(|e| not_elf(e.to_string()))?;
    ensure!(
        !segments
            .iter()
            .any(|ph| ph.p_type(endian) == elf::PT_INTERP),
        DynamicSnafu { path }
    );
    Ok(())
}

#[cfg(test)]
mod test {
    use super::*;
    use object::write::elf::{FileHeader, ProgramHeader, Writer};

    /// Writes a minimal x86_64 ELF executable, with a `PT_INTERP` segment when `dynamic`.
    fn elf(dynamic: bool) -> Vec<u8> {
        let mut out = Vec::new();
        let mut w = Writer::new(object::Endianness::Little, true, &mut out);
        w.reserve_file_header();
        w.reserve_program_headers(1);
        let interp = b"/lib64/ld-linux-x86-64.so.2\0";
        let offset = w.reserve(interp.len(), 1);
        w.write_file_header(&FileHeader {
            os_abi: elf::ELFOSABI_NONE,
            abi_version: 0,
            e_type: elf::ET_EXEC,
            e_machine: elf::EM_X86_64,
            e_entry: 0x401000,
            e_flags: 0,
        })
        .unwrap();
        w.write_program_header(&ProgramHeader {
            p_type: if dynamic {
                elf::PT_INTERP
            } else {
                elf::PT_LOAD
            },
            p_flags: elf::PF_R,
            p_offset: offset as u64,
            p_vaddr: 0,
            p_paddr: 0,
            p_filesz: interp.len() as u64,
            p_memsz: interp.len() as u64,
            p_align: 1,
        });
        w.write(interp);
        out
    }

    fn write(dir: &tempfile::TempDir, name: &str, bytes: &[u8]) -> PathBuf {
        let path = dir.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    #[test]
    fn rejects_dynamic_elf() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(&dir, "dynamic", &elf(true));
        let err = check_static(&path).unwrap_err();
        assert!(matches!(err, Error::Dynamic { .. }), "{err}");
        let msg = err.to_string();
        assert!(msg.contains("musl") && msg.contains(BINARY_ENV), "{msg}");
    }

    #[test]
    fn accepts_static_elf() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(&dir, "static", &elf(false));
        check_static(&path).unwrap();
    }

    /// The test binary has the same linkage as pint built for the same target.
    #[test]
    fn preflight_matches_target_linkage() {
        let exe = std::env::current_exe().unwrap();
        let result = check_static(&exe);
        if cfg!(target_env = "musl") {
            result.unwrap();
        } else {
            assert!(matches!(result.unwrap_err(), Error::Dynamic { .. }));
        }
    }

    #[test]
    fn rejects_non_elf() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(&dir, "script", b"#!/bin/sh\necho hi\n");
        assert!(matches!(
            check_static(&path).unwrap_err(),
            Error::NotElf { .. }
        ));
    }

    #[test]
    fn mount_mode_attaches_binary_read_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(&dir, "static", &elf(false));
        let bin = ToolsBinary::new(path.clone(), Mode::Mount).unwrap();
        let attachments = bin.attachments();
        assert_eq!(attachments.len(), 1);
        let Attachment::Mount(mount) = &attachments[0] else {
            panic!("expected a mount");
        };
        assert_eq!(mount.source, path);
        assert_eq!(mount.target, Path::new(MOUNT_POINT));
        let copy = ToolsBinary::new(bin.path().to_path_buf(), Mode::Copy).unwrap();
        assert!(copy.attachments().is_empty());
    }
}
