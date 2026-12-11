//! Reading a local OCI image layout (<https://github.com/opencontainers/image-spec/blob/main/image-layout.md>),
//! for `kit-image` sources pinned to a `local-path`.
//!
//! The layout is a directory, or an uncompressed tar archive of one, which is unpacked into a
//! temporary directory. Every blob read is verified against its descriptor.

use super::kit_image::{check_digest, error};
use edo::storage::Digest;
use ocilot::index::Index;
use ocilot::layer::{Layer, Reader};
use ocilot::models::{MediaType, Platform};
use ocilot::progress::NoopHandle;
use snafu::{OptionExt, ResultExt};
use std::path::{Path, PathBuf};
use tokio::io::AsyncReadExt;

const INDEX: &str = "index.json";

/// The identity of the layout at `path`: its `index.json` for a directory, whose blobs are
/// content-addressed, or the whole archive.
pub(crate) async fn digest(path: &Path) -> std::io::Result<Digest> {
    let mut hasher = Digest::builder();
    if path.is_dir() {
        hasher.update(b"oci-layout\0");
        hasher.update(tokio::fs::read(path.join(INDEX)).await?);
    } else {
        hasher.update(b"oci-archive\0");
        let mut file = tokio::fs::File::open(path).await?;
        let mut buffer = vec![0; 1 << 20];
        loop {
            let read = file.read(&mut buffer).await?;
            if read == 0 {
                break;
            }
            hasher.update(&buffer[..read]);
        }
    }
    Ok(hasher.build())
}

/// An opened layout.
pub(crate) struct Layout {
    path: PathBuf,
    dir: PathBuf,
    /// The unpacked archive, removed on drop.
    _unpacked: Option<tempfile::TempDir>,
}

impl Layout {
    pub async fn open(path: &Path) -> std::io::Result<Self> {
        if path.is_dir() {
            return Ok(Self {
                path: path.to_path_buf(),
                dir: path.to_path_buf(),
                _unpacked: None,
            });
        }
        let archive = path.to_path_buf();
        let unpacked = tokio::task::spawn_blocking(move || -> std::io::Result<_> {
            let dir = tempfile::tempdir()?;
            tar::Archive::new(std::fs::File::open(&archive)?).unpack(dir.path())?;
            Ok(dir)
        })
        .await
        .map_err(std::io::Error::other)??;
        Ok(Self {
            path: path.to_path_buf(),
            dir: unpacked.path().to_path_buf(),
            _unpacked: Some(unpacked),
        })
    }

    fn invalid(&self, message: impl Into<String>) -> error::Error {
        error::Error::Layout {
            path: self.path.clone(),
            message: message.into(),
        }
    }

    /// `blobs/<algorithm>/<hex>` for `digest`.
    fn blob_path(&self, digest: &str) -> Result<PathBuf, error::Error> {
        let (algorithm, hex) = digest.split_once(':').context(error::LayoutSnafu {
            path: &self.path,
            message: format!("digest '{digest}' has no algorithm"),
        })?;
        let safe = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric());
        if !safe(algorithm) || !safe(hex) {
            return Err(self.invalid(format!("invalid digest '{digest}'")));
        }
        Ok(self.dir.join("blobs").join(algorithm).join(hex))
    }

    /// Reads the blob of `descriptor`, verified.
    pub async fn read_blob(
        &self,
        source: &str,
        descriptor: &Layer,
    ) -> Result<Vec<u8>, error::Error> {
        let path = self.blob_path(descriptor.digest())?;
        let bytes = tokio::fs::read(&path)
            .await
            .context(error::LayoutIoSnafu { path })?;
        check_digest(source, descriptor, &bytes)?;
        Ok(bytes)
    }

    /// Opens the blob of `descriptor` for streaming; the reader verifies it at EOF.
    pub async fn open_blob(&self, descriptor: &Layer) -> Result<Reader, error::Error> {
        let path = self.blob_path(descriptor.digest())?;
        let file = tokio::fs::File::open(&path)
            .await
            .context(error::LayoutIoSnafu { path })?;
        Reader::new(
            file,
            Box::new(NoopHandle),
            Some(descriptor.digest().to_string()),
            Some(descriptor.size()),
        )
        .context(error::OciSnafu)
    }

    /// The descriptor of the image manifest for `platform`, from `index.json` or an image
    /// index it lists.
    pub async fn platform_manifest(
        &self,
        platform: &Platform,
    ) -> Result<Option<Layer>, error::Error> {
        let path = self.dir.join(INDEX);
        let bytes = tokio::fs::read(&path)
            .await
            .context(error::LayoutIoSnafu { path: &path })?;
        let index: Index =
            serde_json::from_slice(&bytes).context(error::LayoutJsonSnafu { path })?;
        let source = self.path.display().to_string();
        let mut indexes = vec![index];
        // `index.json` lists either the platform manifests or the image index that does.
        for depth in 0..2 {
            let mut nested = Vec::new();
            for index in &indexes {
                for descriptor in index.manifests() {
                    match descriptor.media_type() {
                        MediaType::Manifest | MediaType::DockerManifest
                            if descriptor.platform().as_ref() == Some(platform) =>
                        {
                            return Ok(Some(descriptor.clone()));
                        }
                        MediaType::ImageIndex | MediaType::DockerManifestList if depth == 0 => {
                            let bytes = self.read_blob(&source, descriptor).await?;
                            nested.push(
                                serde_json::from_slice(&bytes)
                                    .context(error::LayoutJsonSnafu { path: &self.path })?,
                            );
                        }
                        _ => {}
                    }
                }
            }
            indexes = nested;
        }
        Ok(None)
    }
}

#[cfg(test)]
mod test {
    use super::*;

    fn descriptor(media_type: &str, bytes: &[u8], platform: Option<&str>) -> serde_json::Value {
        let mut value = serde_json::json!({
            "mediaType": media_type,
            "size": bytes.len(),
            "digest": ocilot::layer::digest_bytes(None, bytes).unwrap(),
        });
        if let Some(arch) = platform {
            value["platform"] = serde_json::json!({"os": "linux", "architecture": arch});
        }
        value
    }

    fn write_blob(dir: &Path, bytes: &[u8]) {
        let digest = ocilot::layer::digest_bytes(None, bytes).unwrap();
        let hex = digest.strip_prefix("sha256:").unwrap();
        std::fs::create_dir_all(dir.join("blobs/sha256")).unwrap();
        std::fs::write(dir.join("blobs/sha256").join(hex), bytes).unwrap();
    }

    /// A layout whose `index.json` lists an image index with an amd64 and an arm64 manifest.
    fn layout(dir: &Path) -> Vec<u8> {
        let manifest = |arch: &str| {
            serde_json::to_vec(&serde_json::json!({
                "schemaVersion": 2,
                "mediaType": "application/vnd.oci.image.manifest.v1+json",
                "config": descriptor("application/vnd.oci.image.config.v1+json", arch.as_bytes(), None),
                "layers": [],
            }))
            .unwrap()
        };
        let (amd, arm) = (manifest("amd64"), manifest("arm64"));
        write_blob(dir, &amd);
        write_blob(dir, &arm);
        let index = serde_json::to_vec(&serde_json::json!({
            "schemaVersion": 2,
            "mediaType": "application/vnd.oci.image.index.v1+json",
            "manifests": [
                descriptor("application/vnd.oci.image.manifest.v1+json", &amd, Some("amd64")),
                descriptor("application/vnd.oci.image.manifest.v1+json", &arm, Some("arm64")),
            ],
        }))
        .unwrap();
        write_blob(dir, &index);
        let top = serde_json::to_vec(&serde_json::json!({
            "schemaVersion": 2,
            "mediaType": "application/vnd.oci.image.index.v1+json",
            "manifests": [descriptor("application/vnd.oci.image.index.v1+json", &index, None)],
        }))
        .unwrap();
        std::fs::write(dir.join(INDEX), &top).unwrap();
        arm
    }

    #[tokio::test]
    async fn selects_the_platform_manifest_through_a_nested_index() {
        let dir = tempfile::tempdir().unwrap();
        let arm = layout(dir.path());
        let layout = Layout::open(dir.path()).await.unwrap();
        let platform = crate::source::kit_image::twoliter_arch_to_oci_platform("aarch64");
        let descriptor = layout.platform_manifest(&platform).await.unwrap().unwrap();
        assert_eq!(layout.read_blob("test", &descriptor).await.unwrap(), arm);
        let riscv = crate::source::kit_image::twoliter_arch_to_oci_platform("riscv64");
        assert!(layout.platform_manifest(&riscv).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn rejects_tampered_blobs_and_reads_archives() {
        let dir = tempfile::tempdir().unwrap();
        let arm = layout(dir.path());
        let archive = tempfile::NamedTempFile::new().unwrap();
        let mut builder = tar::Builder::new(std::fs::File::create(archive.path()).unwrap());
        builder.append_dir_all(".", dir.path()).unwrap();
        builder.finish().unwrap();
        drop(builder);

        let platform = crate::source::kit_image::twoliter_arch_to_oci_platform("aarch64");
        let from_archive = Layout::open(archive.path()).await.unwrap();
        let descriptor = from_archive
            .platform_manifest(&platform)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            from_archive.read_blob("test", &descriptor).await.unwrap(),
            arm
        );
        assert_ne!(
            digest(archive.path()).await.unwrap(),
            digest(dir.path()).await.unwrap()
        );

        let hex = descriptor.digest().strip_prefix("sha256:").unwrap();
        std::fs::write(dir.path().join("blobs/sha256").join(hex), b"tampered").unwrap();
        let layout = Layout::open(dir.path()).await.unwrap();
        assert!(layout.read_blob("test", &descriptor).await.is_err());
    }
}
