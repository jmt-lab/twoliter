//! twoliter's registry access for `twoliter_project`, backed by the bundled `krane`.

use anyhow::Result;
use async_trait::async_trait;
use oci_cli_wrapper::ImageTool;
use std::collections::HashMap;
use std::path::Path;
use twoliter_project::ImageResolver;

/// Resolves images with an [`ImageTool`].
#[derive(Debug)]
pub(crate) struct KraneResolver(ImageTool);

impl KraneResolver {
    /// Uses the `krane` binary embedded in twoliter.
    pub(crate) fn builtin() -> Self {
        Self(ImageTool::from_builtin_krane())
    }
}

#[async_trait]
impl ImageResolver for KraneResolver {
    async fn get_manifest(&self, uri: &str) -> Result<Vec<u8>> {
        Ok(self.0.get_manifest(uri).await?)
    }

    async fn get_config_labels(&self, uri: &str) -> Result<HashMap<String, String>> {
        Ok(self.0.get_config(uri).await?.labels)
    }

    async fn pull_oci_image(&self, path: &Path, uri: &str) -> Result<()> {
        Ok(self.0.pull_oci_image(path, uri).await?)
    }
}
