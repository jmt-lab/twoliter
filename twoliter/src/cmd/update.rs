use crate::project_resolver::KraneResolver;
use anyhow::Result;
use clap::Parser;
use std::path::PathBuf;
use twoliter_project as project;

#[derive(Debug, Parser)]
pub(crate) struct Update {
    /// Path to Twoliter.toml. Will search for Twoliter.toml when absent
    #[clap(long = "project-path")]
    pub(crate) project_path: Option<PathBuf>,
}

impl Update {
    pub(super) async fn run(&self) -> Result<()> {
        let project = project::load_or_find_project(self.project_path.clone()).await?;
        project.create_lock(&KraneResolver::builtin()).await?;
        Ok(())
    }
}
