use crate::project_resolver::KraneResolver;
use anyhow::Result;
use clap::Parser;
use std::path::PathBuf;
use twoliter_project::{self as project, Locked};

#[derive(Debug, Parser)]
pub(crate) struct Fetch {
    /// Path to Twoliter.toml. Will search for Twoliter.toml when absent
    #[clap(long = "project-path")]
    pub(crate) project_path: Option<PathBuf>,

    /// Architecture of images to fetch
    #[clap(long = "arch", default_value = "x86_64")]
    pub(crate) arch: String,
}

impl Fetch {
    pub(super) async fn run(&self) -> Result<()> {
        let project = project::load_or_find_project(self.project_path.clone()).await?;
        let resolver = KraneResolver::builtin();
        let project = project.load_lock::<Locked>(&resolver).await?;
        project.fetch(&resolver, self.arch.as_str()).await?;
        Ok(())
    }
}
