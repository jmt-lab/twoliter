//! The multicall tool table (docs/pint/03).
//!
//! When pint is invoked under one of these names, typically through a `bin/<tool> -> pint`
//! symlink inside a build container, it runs that tool instead of its own CLI.

pub mod stage;

use std::ffi::{OsStr, OsString};
use std::process::ExitCode;

/// A tool that the pint binary can run in place of its own CLI.
#[derive(Debug, Clone, Copy)]
pub struct Tool {
    /// The executable name the build scripts call the tool by.
    pub name: &'static str,
    entry: fn(Vec<OsString>) -> ExitCode,
}

impl Tool {
    /// Runs the tool. `args` includes argv0.
    pub fn run<I, T>(&self, args: I) -> ExitCode
    where
        I: IntoIterator<Item = T>,
        T: Into<OsString>,
    {
        (self.entry)(args.into_iter().map(Into::into).collect())
    }
}

static TOOLS: &[Tool] = &[
    Tool {
        name: "ukisys",
        entry: ukisys::run::<Vec<OsString>, OsString>,
    },
    Tool {
        name: "eif-builder",
        entry: eif_builder::run::<Vec<OsString>, OsString>,
    },
    Tool {
        name: "pcrsys",
        entry: pcrsys::run::<Vec<OsString>, OsString>,
    },
];

/// Every registered tool.
pub fn all() -> &'static [Tool] {
    TOOLS
}

/// Finds the tool registered under `name`.
pub fn lookup(name: &OsStr) -> Option<&'static Tool> {
    TOOLS.iter().find(|tool| OsStr::new(tool.name) == name)
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn lookup_finds_registered_tools() {
        for tool in all() {
            assert_eq!(lookup(OsStr::new(tool.name)).unwrap().name, tool.name);
        }
        assert!(lookup(OsStr::new("pint")).is_none());
        assert!(lookup(OsStr::new("pubsys")).is_none());
    }

    #[test]
    fn tool_crates_match_fingerprint_roots() {
        let names: Vec<&str> = all().iter().map(|t| t.name).collect();
        assert_eq!(names, crate::fingerprint::TOOL_CRATES);
    }
}
