//! [`twoliter_project::ImageResolver`] over `ocilot`, so `pint update` writes `Twoliter.lock`
//! through twoliter's own lock code.

use anyhow::Context as _;
use async_trait::async_trait;
use ocilot::image::Image;
use ocilot::index::Index;
use ocilot::oci::OciOptions;
use ocilot::progress::SharedProgress;
use ocilot::uri::Uri;
use std::collections::HashMap;
use std::path::Path;

/// Reads registries with `ocilot`, the client pint's sources use.
#[derive(Debug, Default, Clone, Copy)]
pub struct OcilotResolver;

#[async_trait]
impl twoliter_project::ImageResolver for OcilotResolver {
    async fn get_manifest(&self, uri: &str) -> anyhow::Result<Vec<u8>> {
        let parsed = Uri::new(uri)
            .await
            .with_context(|| format!("invalid image uri '{uri}'"))?;
        let index = Index::fetch(&parsed)
            .await
            .with_context(|| format!("failed to fetch the manifest list of '{uri}'"))?;
        Ok(index.manifest_bytes()?.to_vec())
    }

    async fn get_config_labels(&self, uri: &str) -> anyhow::Result<HashMap<String, String>> {
        let parsed = Uri::new(uri)
            .await
            .with_context(|| format!("invalid image uri '{uri}'"))?;
        let image = Image::fetch(&parsed, None)
            .await
            .with_context(|| format!("failed to fetch the manifest of '{uri}'"))?;
        let config = image
            .fetch_config(&parsed)
            .await
            .with_context(|| format!("failed to fetch the config of '{uri}'"))?;
        Ok(config.config.labels)
    }

    async fn pull_oci_image(&self, path: &Path, uri: &str) -> anyhow::Result<()> {
        let parsed = Uri::new(uri)
            .await
            .with_context(|| format!("invalid image uri '{uri}'"))?;
        let index = Index::fetch(&parsed)
            .await
            .with_context(|| format!("failed to fetch the manifest list of '{uri}'"))?;
        let file = tokio::fs::File::create(path)
            .await
            .with_context(|| format!("failed to create '{}'", path.display()))?;
        index
            .to_oci(
                &parsed,
                file,
                SharedProgress::none(),
                &OciOptions::builder().annotate_ref(true).build(),
            )
            .await
            .with_context(|| format!("failed to pull '{uri}' to '{}'", path.display()))?;
        Ok(())
    }
}
