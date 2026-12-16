//! `pint publish kit`: pushes a local kit's per-arch OCI archives and a multi-platform index to
//! its vendor's registry with `ocilot`, as pubsys's `publish-kit` does with krane
//! (`tools/pubsys/src/kit/publish_kit`).
//!
//! The per-arch manifests are pushed with their archive bytes, so their digests match krane's.
//! The index can't match byte for byte: `crane index append` adds an `artifactType` (the config
//! media type) to each descriptor, which `ocilot`'s descriptors have no field for. Otherwise the
//! index is the same: an OCI image index of the manifests in arch order, each with the
//! `platform` of its image config.

use super::{Error, KitArchiveSnafu, OciSnafu, Result};
use ocilot::image::Image;
use ocilot::index::Index;
use ocilot::layer::{Layer, digest_bytes};
use ocilot::models::Platform;
use ocilot::uri::Uri;
use snafu::{OptionExt, ResultExt, ensure};
use std::path::{Path, PathBuf};

/// The arches `publish-kit` looks for, in the order their manifests go in the index.
pub const ARCHES: [&str; 2] = ["aarch64", "x86_64"];

/// Where and what to push.
#[derive(Debug, Clone)]
pub struct KitPush {
    /// The vendor's registry, from Infra.toml.
    pub registry: String,
    /// The repository under the registry; the kit's name unless overridden.
    pub repository: String,
    /// The kit version, with its `v` prefix, as the tags and archive names carry it.
    pub version: String,
    pub build_id: String,
}

impl KitPush {
    /// The archive of `kit` for `arch`, as `pint export` and buildsys name it.
    pub fn archive(&self, kit_dir: &Path, kit: &str, arch: &str) -> PathBuf {
        kit_dir.join(format!(
            "{kit}-{}-{}-{arch}.tar",
            self.version, self.build_id
        ))
    }

    /// The per-arch tag.
    pub fn arch_uri(&self, arch: &str) -> String {
        format!(
            "{}/{}:{}-{}-{arch}",
            self.registry, self.repository, self.version, self.build_id
        )
    }

    /// The tag of the multi-platform index.
    pub fn uri(&self) -> String {
        format!("{}/{}:{}", self.registry, self.repository, self.version)
    }
}

fn io(path: &Path) -> impl FnOnce(std::io::Error) -> Error + '_ {
    move |source| Error::Io {
        path: path.to_path_buf(),
        source,
    }
}

fn invalid(path: &Path, message: impl Into<String>) -> Error {
    Error::KitArchive {
        path: path.to_path_buf(),
        message: message.into(),
    }
}

/// The path of blob `digest` in an unpacked OCI layout.
fn blob(layout: &Path, digest: &str) -> Result<PathBuf> {
    let (algorithm, hex) = digest.split_once(':').with_context(|| KitArchiveSnafu {
        path: layout.to_path_buf(),
        message: format!("invalid digest `{digest}`"),
    })?;
    Ok(layout.join("blobs").join(algorithm).join(hex))
}

/// Uploads blob `digest` of `layout` to `uri`'s repository, unless the registry has it.
async fn upload(uri: &Uri, layout: &Path, layer: &Layer) -> Result<()> {
    let path = blob(layout, layer.digest())?;
    let what = || format!("failed to upload blob {}", layer.digest());
    let Some(mut writer) = Layer::create(
        uri,
        layer.media_type(),
        layer.size(),
        Some(layer.digest().to_string()),
        None,
    )
    .await
    .with_context(|_| OciSnafu { what: what() })?
    else {
        return Ok(());
    };
    let mut reader = tokio::fs::File::open(&path).await.map_err(io(&path))?;
    Layer::copy(&mut reader, &mut writer, layer.size())
        .await
        .with_context(|_| OciSnafu { what: what() })?;
    writer
        .layer()
        .await
        .with_context(|_| OciSnafu { what: what() })?;
    Ok(())
}

/// Pushes the single image of the OCI archive `archive` to `target`, as `crane push` pushes an
/// unpacked layout: blobs first, then the manifest with its original bytes. Returns its index
/// descriptor, with the platform of its config.
async fn push_archive(archive: &Path, target: &str) -> Result<Layer> {
    let unpacked = tempfile::tempdir().map_err(io(archive))?;
    let layout = unpacked.path().to_path_buf();
    let (tar_path, dest) = (archive.to_path_buf(), layout.clone());
    tokio::task::spawn_blocking(move || -> Result<()> {
        let file = std::fs::File::open(&tar_path).map_err(io(&tar_path))?;
        tar::Archive::new(file).unpack(&dest).map_err(io(&tar_path))
    })
    .await
    .map_err(|e| invalid(archive, e.to_string()))??;
    let index_path = layout.join("index.json");
    let index: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&index_path).map_err(io(&index_path))?)
            .map_err(|e| invalid(archive, format!("index.json: {e}")))?;
    let manifests = index["manifests"]
        .as_array()
        .ok_or_else(|| invalid(archive, "index.json has no manifests"))?;
    ensure!(
        manifests.len() == 1,
        KitArchiveSnafu {
            path: archive.to_path_buf(),
            message: format!("expected one image, found {}", manifests.len()),
        }
    );
    let digest = manifests[0]["digest"]
        .as_str()
        .ok_or_else(|| invalid(archive, "index.json's manifest has no digest"))?;
    let manifest_path = blob(&layout, digest)?;
    let bytes = tokio::fs::read(&manifest_path)
        .await
        .map_err(io(&manifest_path))?;
    let image = Image::read(&mut bytes.as_slice(), None)
        .await
        .with_context(|_| OciSnafu {
            what: format!("invalid manifest in {}", archive.display()),
        })?;

    let config_path = blob(&layout, image.config().digest())?;
    let config: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&config_path).map_err(io(&config_path))?)
            .map_err(|e| invalid(archive, format!("image config: {e}")))?;
    let field = |name: &str| -> Result<String> {
        Ok(config[name]
            .as_str()
            .ok_or_else(|| invalid(archive, format!("image config has no {name}")))?
            .to_string())
    };
    let platform = Platform::builder()
        .architecture(field("architecture")?)
        .os(field("os")?)
        .build();

    let uri = Uri::new(target).await.with_context(|_| OciSnafu {
        what: format!("invalid image uri '{target}'"),
    })?;
    upload(&uri, &layout, image.config()).await?;
    for layer in image.layers() {
        upload(&uri, &layout, layer).await?;
    }
    image.push(&uri).await.with_context(|_| OciSnafu {
        what: format!("failed to push the manifest to {target}"),
    })?;

    let pushed = image.manifest_bytes().with_context(|_| OciSnafu {
        what: format!("invalid manifest in {}", archive.display()),
    })?;
    ensure!(
        pushed.as_ref() == bytes.as_slice(),
        KitArchiveSnafu {
            path: archive.to_path_buf(),
            message: "the manifest would not be pushed with its archive bytes",
        }
    );
    let digest = digest_bytes(None, &pushed).with_context(|_| OciSnafu {
        what: "failed to digest the manifest".to_string(),
    })?;
    Ok(Layer::builder()
        .media_type(image.media_type().clone())
        .digest(digest)
        .size(pushed.len())
        .platform(platform)
        .build())
}

/// Pushes the archives of `kit` in `kit_dir` for each of [`ARCHES`] that has one, then the
/// multi-platform index of them. Returns the index's tag.
pub async fn publish(kit_dir: &Path, kit: &str, push: &KitPush) -> Result<String> {
    let mut manifests = Vec::new();
    for arch in ARCHES {
        let archive = push.archive(kit_dir, kit, arch);
        if !archive.exists() {
            tracing::debug!("kit image does not exist for arch {arch}");
            continue;
        }
        let target = push.arch_uri(arch);
        tracing::info!("pushing kit image for platform {arch} to {target}");
        manifests.push(push_archive(&archive, &target).await?);
    }
    ensure!(
        !manifests.is_empty(),
        KitArchiveSnafu {
            path: kit_dir.to_path_buf(),
            message: format!(
                "no kit archive for any arch, such as {}",
                push.archive(kit_dir, kit, ARCHES[1])
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
            ),
        }
    );
    let target = push.uri();
    tracing::info!("pushing kit to {target}");
    let uri = Uri::new(&target).await.with_context(|_| OciSnafu {
        what: format!("invalid image uri '{target}'"),
    })?;
    Index::new(&manifests)
        .await
        .push(&uri)
        .await
        .with_context(|_| OciSnafu {
            what: format!("failed to push the index to {target}"),
        })?;
    tracing::info!("successfully published kit to {target}");
    Ok(target)
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn names_match_publish_kit() {
        let push = KitPush {
            registry: "example.com/br".into(),
            repository: "core-kit".into(),
            version: "v1.2.3".into(),
            build_id: "abcdef12".into(),
        };
        assert_eq!(
            push.archive(Path::new("/k"), "core-kit", "x86_64"),
            Path::new("/k/core-kit-v1.2.3-abcdef12-x86_64.tar")
        );
        assert_eq!(
            push.arch_uri("aarch64"),
            "example.com/br/core-kit:v1.2.3-abcdef12-aarch64"
        );
        assert_eq!(push.uri(), "example.com/br/core-kit:v1.2.3");
    }

    /// The index descriptors serialize as crane's do, less its `artifactType`.
    #[tokio::test]
    async fn index_matches_crane_but_artifact_type() {
        let layer = Layer::builder()
            .media_type(ocilot::models::MediaType::Manifest)
            .digest("sha256:00")
            .size(10_usize)
            .platform(
                Platform::builder()
                    .architecture("amd64")
                    .os("linux")
                    .build(),
            )
            .build();
        let index = Index::new(&[layer]).await;
        let bytes = index.manifest_bytes().unwrap();
        assert_eq!(
            std::str::from_utf8(&bytes).unwrap(),
            r#"{"schemaVersion":2,"mediaType":"application/vnd.oci.image.index.v1+json","manifests":[{"mediaType":"application/vnd.oci.image.manifest.v1+json","size":10,"digest":"sha256:00","platform":{"architecture":"amd64","os":"linux"}}]}"#
        );
    }
}
