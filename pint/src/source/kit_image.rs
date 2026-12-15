//! `kit-image` source: fetch a Bottlerocket kit image from an OCI
//! registry and mirror it into the local edo cache as a native edo
//! artifact.
//!
//! ### Shape of the stored artifact
//!
//! Rather than wrap the whole pulled image in a single opaque OCI
//! archive (which edo would treat as a non-archive and dump verbatim
//! at stage time), we mirror the selected-platform image directly:
//!
//! * Each **content layer** from the OCI image manifest is copied
//!   byte-for-byte into an edo layer tagged
//!   [`MediaType::Tar`]`(compression)`. Copying preserves the OCI
//!   layer digest so publishing can republish the layer
//!   as a pass-through blob without recomputing anything.
//! * The kit metadata document (the base64-encoded blob from the
//!   [`KIT_METADATA_LABEL`] image-config label) is decoded and
//!   flattened onto [`Config::metadata`]. The shape matches
//!   `KitTransform::build_kit_metadata` so downstream code that
//!   reads `metadata["sdk"]` works uniformly for both external kits
//!   fetched here and kits built locally.
//!
//! Because each content layer is `MediaType::Tar`, edo's
//! `Environment::stage` decompresses + extracts them into the
//! destination directory the caller provided. That's what puts the
//! RPMs on disk under `deps/rpms/…` for the rootfs transform.

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use futures::{StreamExt, TryStreamExt};
use semver::Version;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use snafu::{OptionExt, ResultExt, ensure};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use edo::{
    context::{Context, Element, FromElement, Log},
    record,
    source::{SourceImpl, SourceResult},
    storage::{Artifact, Compression, Config, Digest, Id, LayerOptions, MediaType, Storage},
};
use ocilot::{
    index::Index,
    models::{Compression as OciCompression, MediaType as OciMediaType, Platform},
    uri::Uri,
};

/// The OCI image-config label that carries the base64-encoded
/// [`KitMetadata`] blob written by the `kit` transform.
///
/// This must match the label emitted by `cmd::publish` and the label
/// used on all published Bottlerocket kit images.
pub const KIT_METADATA_LABEL: &str = "dev.bottlerocket.kit.v4";

/// A reference to another kit or the SDK, as recorded in [`KitMetadata`].
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct KitRef {
    pub name: String,
    pub vendor: String,
    pub version: Version,
}

/// The subset of the Bottlerocket kit metadata document the source and
/// vendor consume.
///
/// The full schema is documented at `doc/transforms/kit-metadata.md`.
/// Additional fields on the on-disk document are ignored so the source
/// stays forward-compatible with additions that don't affect resolution.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct KitMetadata {
    pub name: String,
    pub version: Version,
    /// The SDK the kit was built against.
    pub sdk: KitRef,
    /// Kits this kit composes on top of.
    #[serde(default)]
    pub kit: Vec<KitRef>,
}

impl KitMetadata {
    /// Decode a base64-encoded metadata label into a `KitMetadata`.
    pub fn from_label(label: &str) -> Result<Self, error::Error> {
        let bytes = BASE64
            .decode(label.trim())
            .context(error::MetadataBase64Snafu)?;
        serde_json::from_slice(&bytes).context(error::MetadataDecodeSnafu)
    }

    /// Encode this metadata as a base64 label suitable for the
    /// [`KIT_METADATA_LABEL`] OCI image-config label.
    pub fn to_label(&self) -> Result<String, error::Error> {
        let bytes = serde_json::to_vec(self).context(error::MetadataEncodeSnafu)?;
        Ok(BASE64.encode(bytes))
    }
}

/// Configuration for the `kit-image` source.
///
/// Mirrors edo-core's `ImageSource` (`uri`, `ref` digest, optional
/// `platform`), or names a local OCI image layout with `path` (a
/// `local-path` pin). A `ref` of the form `twoliter:<digest>` is a
/// `Twoliter.lock` digest ([`super::twoliter_image`]). `vendor`, `name`, and `version` are accepted for
/// diagnostics and ignored, so the source can be constructed from a
/// resolver-produced element (which only carries `uri` + `ref`).
#[derive(Deserialize, Debug, Clone)]
struct KitImageConfig {
    #[serde(default)]
    uri: Option<String>,
    #[serde(rename = "ref", default)]
    reference: Option<String>,
    #[serde(default)]
    path: Option<PathBuf>,
    #[serde(default)]
    platform: Option<Platform>,
    #[serde(default)]
    #[allow(dead_code)]
    vendor: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    name: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    version: Option<Version>,
}

/// Where a kit image comes from.
#[derive(Debug, Clone)]
enum Origin {
    /// A registry image (e.g. `public.ecr.aws/bottlerocket/core-kit:v1.42.0`) with its
    /// expected merkle digest (matches edo-core's `ImageSource`).
    Registry { uri: String, digest: Digest },
    /// A registry image locked by a legacy `Twoliter.lock`, with that lock's digest.
    Twoliter { uri: String, digest: String },
    /// A local OCI image layout: a directory, or an uncompressed tar archive of one.
    Layout { path: PathBuf },
}

/// The `kit-image` source.
#[derive(Debug, Clone)]
pub struct KitImageSource {
    origin: Origin,
    /// Optional target platform. Omitting picks the host platform.
    platform: Option<Platform>,
}

#[async_trait]
impl FromElement for KitImageSource {
    type Error = error::Error;

    async fn new(element: &Element, _ctx: &Context) -> Result<Self, error::Error> {
        let cfg: KitImageConfig = element.get()?;
        let origin = match (cfg.uri, cfg.reference, cfg.path) {
            (Some(uri), Some(reference), None) => {
                match super::twoliter_image::parse_twoliter_ref(&reference) {
                    Some(digest) => Origin::Twoliter {
                        uri,
                        digest: digest.to_string(),
                    },
                    None => Origin::Registry {
                        uri,
                        digest: Digest::try_from(reference.as_str())
                            .map_err(Box::new)
                            .context(error::RefSnafu { reference })?,
                    },
                }
            }
            (None, None, Some(path)) => Origin::Layout { path },
            _ => {
                return error::ConfigSnafu {
                    addr: element.addr.clone(),
                }
                .fail();
            }
        };
        Ok(Self {
            origin,
            platform: cfg.platform,
        })
    }
}

#[async_trait]
impl SourceImpl for KitImageSource {
    async fn get_unique_id(&self) -> SourceResult<Id> {
        // Fold the target architecture into the Id so cross-compile
        // builds don't cache-collide: two builds targeting different
        // arches from the same registry image otherwise share
        // `(name, digest)` and would reuse each other's mirrored
        // (arch-specific) content layers.
        //
        // The digest itself is index-wide (merkle of every platform's
        // manifest digest), so it stays stable across arches; edo's
        // `Id` is a `(name, arch, version, digest)` tuple with all
        // fields participating in equality/hash, so tagging `arch`
        // here is what separates the cache entries.
        let platform = self.platform.clone().unwrap_or_default();
        let (name, digest) = match &self.origin {
            Origin::Registry { uri, digest } => (uri.clone(), digest.clone()),
            Origin::Twoliter { uri, digest } => (
                uri.clone(),
                super::twoliter_image::id_digest(digest)
                    .map_err(Box::new)
                    .context(error::TwoliterSnafu)?,
            ),
            Origin::Layout { path } => (
                path.display().to_string(),
                super::oci_layout::digest(path)
                    .await
                    .context(error::LayoutIoSnafu { path })?,
            ),
        };
        Ok(Id::builder()
            .name(name)
            .digest(digest)
            .arch(oci_to_twoliter_arch(&platform))
            .build())
    }

    async fn fetch(&self, log: &Log, storage: &Storage) -> SourceResult<Artifact> {
        let id = self.get_unique_id().await?;
        let platform = self.platform.clone().unwrap_or_default();
        match &self.origin {
            Origin::Registry { uri, .. } | Origin::Twoliter { uri, .. } => {
                self.fetch_registry(log, storage, id, uri, platform).await
            }
            Origin::Layout { path } => fetch_layout(log, storage, id, path, platform).await,
        }
    }
}

impl KitImageSource {
    async fn fetch_registry(
        &self,
        log: &Log,
        storage: &Storage,
        id: Id,
        source: &str,
        platform: Platform,
    ) -> SourceResult<Artifact> {
        let uri = Uri::new(source).await.context(error::OciSnafu)?;

        // Pull the manifest index and verify the merkle digest before
        // writing anything to storage.
        let index = Index::fetch(&uri).await.context(error::OciSnafu)?;
        if let Origin::Twoliter { digest, .. } = &self.origin {
            super::twoliter_image::verify(source, &index, digest)
                .map_err(Box::new)
                .context(error::TwoliterSnafu)?;
        } else {
            let mut hasher = Digest::builder();
            for manifest in index.manifests().iter() {
                hasher.update(manifest.digest().as_bytes());
            }
            let digest = hasher.build();
            ensure!(
                *id.digest() == digest,
                error::DigestSnafu {
                    actual: digest.clone(),
                    expected: id.digest().clone(),
                }
            );
        }

        // Verify the metadata label on the platform-selected image
        // config before we materialize the layer, so a non-kit OCI image
        // fails fast without polluting the cache.
        let image = index
            .fetch_image(&uri, Some(platform.clone()))
            .await
            .context(error::OciSnafu)?
            .context(error::MissingImageSnafu {
                uri: source,
                platform: platform.clone(),
            })?;
        // The merkle digest covers the index's manifest digests, so the platform manifest must
        // hash to its descriptor for the layers it lists to be the locked ones.
        let descriptor = index
            .manifests()
            .iter()
            .find(|m| m.platform() == Some(platform.clone()))
            .context(error::MissingImageSnafu {
                uri: source,
                platform: platform.clone(),
            })?;
        let manifest_bytes = image.manifest_bytes().context(error::OciSnafu)?;
        check_digest(source, descriptor, &manifest_bytes)?;
        let image_config = image.fetch_config(&uri).await.context(error::OciSnafu)?;
        let mut artifact = kit_artifact(id, source, &image_config)?;

        record!(
            log,
            "pull",
            "mirroring kit image from {} for platform {} ({} content layer(s))",
            uri,
            platform,
            image.layers().len()
        );
        // Several layers download at once, as ocilot's own pulls do; `buffered` keeps the
        // manifest's layer order.
        let downloads: Vec<_> = image
            .layers()
            .iter()
            .map(|image_layer| {
                mirror_registry_layer(log, storage, source, &uri, image_layer, &platform)
            })
            .collect();
        let layers: Vec<edo::storage::Layer> = futures::stream::iter(downloads)
            .buffered(CONCURRENT_LAYERS)
            .try_collect()
            .await?;
        artifact.layers_mut().extend(layers);

        storage.safe_save(&artifact).await?;
        Ok(artifact)
    }
}

/// Mirrors the `platform` image of the OCI layout at `path`, verifying every blob it reads
/// against its descriptor.
async fn fetch_layout(
    log: &Log,
    storage: &Storage,
    id: Id,
    path: &Path,
    platform: Platform,
) -> SourceResult<Artifact> {
    let source = path.display().to_string();
    let layout = super::oci_layout::Layout::open(path)
        .await
        .context(error::LayoutIoSnafu { path })?;
    let descriptor =
        layout
            .platform_manifest(&platform)
            .await?
            .context(error::MissingImageSnafu {
                uri: &source,
                platform: platform.clone(),
            })?;
    let image: ocilot::image::Image =
        serde_json::from_slice(&layout.read_blob(&source, &descriptor).await?)
            .context(error::LayoutJsonSnafu { path })?;
    let config: ocilot::models::ImageConfig =
        serde_json::from_slice(&layout.read_blob(&source, image.config()).await?)
            .context(error::LayoutJsonSnafu { path })?;
    let mut artifact = kit_artifact(id, &source, &config)?;

    record!(
        log,
        "pull",
        "mirroring kit image from {} for platform {} ({} content layer(s))",
        source,
        platform,
        image.layers().len()
    );
    for image_layer in image.layers().iter() {
        let reader = layout.open_blob(image_layer).await?;
        let layer = mirror_layer(log, storage, &source, image_layer, reader, &platform).await?;
        artifact.layers_mut().push(layer);
    }
    storage.safe_save(&artifact).await?;
    Ok(artifact)
}

/// Fails unless `bytes` hash to `descriptor`'s digest.
pub(crate) fn check_digest(
    source: &str,
    descriptor: &ocilot::layer::Layer,
    bytes: &[u8],
) -> Result<(), error::Error> {
    let actual =
        ocilot::layer::digest_bytes(Some(descriptor.digest()), bytes).context(error::OciSnafu)?;
    ensure!(
        actual == descriptor.digest(),
        error::ManifestDigestSnafu {
            uri: source,
            actual,
            expected: descriptor.digest(),
        }
    );
    Ok(())
}

/// The artifact of a kit image, before its layers: the kit metadata from the
/// [`KIT_METADATA_LABEL`] on its image config, flattened.
fn kit_artifact(
    id: Id,
    source: &str,
    image_config: &ocilot::models::ImageConfig,
) -> Result<Artifact, error::Error> {
    let label = image_config
        .config
        .labels
        .get(KIT_METADATA_LABEL)
        .context(error::MissingMetadataSnafu { uri: source })?;
    let metadata = KitMetadata::from_label(label)?;

    // Build the flattened metadata document. Mirrors the shape
    // `KitTransform::build_kit_metadata` writes for locally-built
    // kits so downstream code (e.g. `cmd::publish`) that reads
    // `metadata["sdk"]` works uniformly for both origins. We omit
    // the `packages` field: the label document does not carry
    // it, and no consumer needs it today.
    let metadata_doc = flatten_kit_metadata(&metadata);
    Ok(Artifact::builder()
        .config(
            Config::builder()
                .id(id)
                .provides(BTreeSet::from_iter([source.to_string()]))
                .metadata(metadata_doc)
                .build(),
        )
        .media_type(MediaType::Manifest)
        .build())
}

/// How many kit layers download at once.
const CONCURRENT_LAYERS: usize = 8;

/// Downloads `image_layer` from the registry at `uri` into an edo layer.
async fn mirror_registry_layer(
    log: &Log,
    storage: &Storage,
    source: &str,
    uri: &Uri,
    image_layer: &ocilot::layer::Layer,
    platform: &Platform,
) -> SourceResult<edo::storage::Layer> {
    let reader = image_layer.open(uri, None).await.context(error::OciSnafu)?;
    mirror_layer(log, storage, source, image_layer, reader, platform).await
}

/// Mirrors one content layer as an edo `Tar(compression)` layer. Copying the compressed bytes
/// verbatim lets us pin the stored digest to the OCI layer's digest so republish can pass the
/// blob through untouched. `reader` verifies the blob against `image_layer`.
async fn mirror_layer(
    log: &Log,
    storage: &Storage,
    source: &str,
    image_layer: &ocilot::layer::Layer,
    mut reader: ocilot::layer::Reader,
    platform: &Platform,
) -> SourceResult<edo::storage::Layer> {
    let edo_compression = map_layer_compression(image_layer.media_type()).with_context(|| {
        error::UnsupportedLayerMediaTypeSnafu {
            uri: source,
            media_type: format!("{:?}", image_layer.media_type()),
        }
    })?;

    // Strip the `sha256:` prefix if present so the digest we
    // pin on the writer matches edo's bare-hex convention.
    let oci_digest = image_layer.digest();
    let bare_digest = oci_digest.strip_prefix("sha256:").unwrap_or(oci_digest);

    let writer = storage.safe_start_layer().await?;
    record!(
        log,
        "pull",
        "mirroring layer sha256:{} ({} bytes, {:?})",
        bare_digest,
        image_layer.size(),
        image_layer.media_type()
    );
    let mut writer_handle = writer.clone();
    ocilot::layer::Layer::copy(&mut reader, &mut writer_handle, image_layer.size())
        .await
        .context(error::OciSnafu)?;
    // `copy` stops at the descriptor's size; draining to EOF checks the digest.
    reader.verify().await.context(error::OciSnafu)?;

    Ok(storage
        .safe_finish_layer(
            &writer,
            &LayerOptions::builder()
                .media_type(MediaType::Tar(edo_compression))
                .platform(platform.clone())
                .build(),
        )
        .await?)
}

/// Flatten a decoded `KitMetadata` label into the JSON shape used on
/// the artifact's `Config::metadata`. Matches
/// `KitTransform::build_kit_metadata` for the fields it can populate
/// (`name`, `version`, `sdk`, `kit`). Unlike locally-built kits, the
/// SDK descriptor here lacks `digest` and `source` because the label
/// does not carry them.
fn flatten_kit_metadata(m: &KitMetadata) -> Value {
    json!({
        "name": m.name,
        "version": m.version.to_string(),
        "sdk": {
            "name": m.sdk.name,
            "vendor": m.sdk.vendor,
            "version": m.sdk.version.to_string(),
        },
        "kit": m
            .kit
            .iter()
            .map(|k| json!({
                "name": k.name,
                "vendor": k.vendor,
                "version": k.version.to_string(),
            }))
            .collect::<Vec<_>>(),
    })
}

/// Translate an OCI platform architecture (`amd64` / `arm64`) into
/// the Rust / twoliter arch spelling (`x86_64` / `aarch64`) used
/// throughout the rest of the crate — matches the direction of the
/// inverse translation performed by `cmd::publish` and the arch
/// argument threaded through every variant transform. Unknown values
/// pass through verbatim so we never silently drop information.
pub(crate) fn oci_to_twoliter_arch(platform: &Platform) -> String {
    match platform.architecture.as_str() {
        "amd64" => "x86_64".to_string(),
        "arm64" => "aarch64".to_string(),
        other => other.to_string(),
    }
}

/// Inverse of [`oci_to_twoliter_arch`]: translate a twoliter/Rust
/// arch spelling into an OCI platform. Used by upstream transforms
/// when they need to synthesize a `platform` block on a resolved
/// kit-image element so the source's [`get_unique_id`] and
/// `fetch` see the caller's target arch.
pub(crate) fn twoliter_arch_to_oci_platform(arch: &str) -> Platform {
    let architecture = match arch {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        other => other,
    };
    Platform::builder()
        .os("linux")
        .architecture(architecture)
        .build()
}

/// Map an ocilot content-layer media type to the corresponding edo
/// [`Compression`]. Only tarball layer types are recognized; anything
/// else returns `None` so the caller surfaces an error rather than
/// silently pretending a non-archive is an archive.
fn map_layer_compression(mt: &OciMediaType) -> Option<Compression> {
    let compression = match mt {
        OciMediaType::Layer(c) | OciMediaType::DockerImageRootfs(c) => c,
        _ => return None,
    };
    Some(match compression {
        OciCompression::None => Compression::None,
        OciCompression::Gzip => Compression::Gzip,
        OciCompression::Bzip2 => Compression::Bzip2,
        OciCompression::Lz4 => Compression::Lz4,
        OciCompression::Xz => Compression::Xz,
        OciCompression::Zstd => Compression::Zstd,
    })
}

pub mod error {
    use ocilot::models::Platform;
    use snafu::Snafu;

    use edo::{
        context::{Addr, error::ContextError},
        source::SourceError,
        storage::Digest,
    };

    #[derive(Snafu, Debug)]
    #[snafu(visibility(pub))]
    pub enum Error {
        #[snafu(transparent)]
        Context {
            #[snafu(source(from(ContextError, Box::new)))]
            source: Box<ContextError>,
        },
        #[snafu(display("kit image has digest '{actual}' when expecting '{expected}'"))]
        Digest { actual: Digest, expected: Digest },
        #[snafu(display(
            "kit image at {uri} has a blob with digest '{actual}' where its descriptor lists \
             '{expected}'"
        ))]
        ManifestDigest {
            uri: String,
            actual: String,
            expected: String,
        },
        #[snafu(display("kit image source {addr} needs either `uri` and `ref`, or `path`"))]
        Config { addr: Addr },
        #[snafu(display("invalid kit image `ref` '{reference}': {source}"))]
        Ref {
            reference: String,
            source: Box<edo::storage::StorageError>,
        },
        #[snafu(display("{source}"))]
        Twoliter {
            source: Box<crate::source::twoliter_image::error::Error>,
        },
        #[snafu(display("failed to read the OCI layout {}: {source}", path.display()))]
        LayoutIo {
            path: std::path::PathBuf,
            source: std::io::Error,
        },
        #[snafu(display("invalid JSON in the OCI layout {}: {source}", path.display()))]
        LayoutJson {
            path: std::path::PathBuf,
            source: serde_json::Error,
        },
        #[snafu(display("invalid OCI layout {}: {message}", path.display()))]
        Layout {
            path: std::path::PathBuf,
            message: String,
        },
        #[snafu(display("kit image source oci error: {source}"))]
        Oci { source: ocilot::error::Error },
        #[snafu(display("invalid kit image source at {addr}: {source}"))]
        Invalid {
            addr: Addr,
            source: serde_json::Error,
        },
        #[snafu(display("io error occured in kit image source: {source}"))]
        Io { source: std::io::Error },
        #[snafu(display(
            "kit image at {uri} is missing the '{}' label",
            super::KIT_METADATA_LABEL
        ))]
        MissingMetadata { uri: String },
        #[snafu(display("kit image at {uri} has no manifest for platform {platform}"))]
        MissingImage { uri: String, platform: Platform },
        #[snafu(display(
            "kit image at {uri} has a content layer with unsupported media type {media_type}"
        ))]
        UnsupportedLayerMediaType { uri: String, media_type: String },
        #[snafu(display("kit metadata label is not valid base64: {source}"))]
        MetadataBase64 { source: base64::DecodeError },
        #[snafu(display("failed to decode kit metadata document: {source}"))]
        MetadataDecode { source: serde_json::Error },
        #[snafu(display("failed to serialize kit metadata document: {source}"))]
        MetadataEncode { source: serde_json::Error },
        #[snafu(transparent)]
        Storage { source: edo::storage::StorageError },
    }

    impl From<Error> for SourceError {
        fn from(value: Error) -> Self {
            Self::Implementation {
                source: Box::new(value),
            }
        }
    }

    impl From<Error> for ContextError {
        fn from(value: Error) -> Self {
            Self::Component {
                source: Box::new(value),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_metadata() -> KitMetadata {
        KitMetadata {
            name: "core-kit".to_string(),
            version: Version::parse("1.42.0").unwrap(),
            sdk: KitRef {
                name: "bottlerocket-sdk".to_string(),
                vendor: "bottlerocket".to_string(),
                version: Version::parse("0.76.0").unwrap(),
            },
            kit: vec![KitRef {
                name: "base-kit".to_string(),
                vendor: "bottlerocket".to_string(),
                version: Version::parse("1.0.0").unwrap(),
            }],
        }
    }

    #[test]
    fn kit_metadata_label_round_trip() {
        let original = sample_metadata();
        let label = original.to_label().expect("encode");
        let decoded = KitMetadata::from_label(&label).expect("decode");
        assert_eq!(original, decoded);
    }

    #[test]
    fn kit_metadata_ignores_unknown_fields() {
        let json = r#"{
            "name": "core-kit",
            "version": "1.42.0",
            "sdk": {"name": "bottlerocket-sdk", "vendor": "bottlerocket", "version": "0.76.0"},
            "kit": [],
            "future_field": {"nested": 1}
        }"#;
        let label = BASE64.encode(json);
        let decoded = KitMetadata::from_label(&label).expect("decode");
        assert_eq!(decoded.name, "core-kit");
        assert_eq!(decoded.sdk.name, "bottlerocket-sdk");
        assert!(decoded.kit.is_empty());
    }

    #[test]
    fn kit_metadata_rejects_bad_base64() {
        assert!(matches!(
            KitMetadata::from_label("this is not base64!!!"),
            Err(error::Error::MetadataBase64 { .. })
        ));
    }

    /// The flattened metadata document must expose `name`, `version`,
    /// `sdk`, and `kit` at the root — the same keys locally-built kits
    /// carry, so `cmd::publish` and any future readers see one shape
    /// regardless of origin.
    #[test]
    fn flatten_kit_metadata_matches_local_shape() {
        let doc = flatten_kit_metadata(&sample_metadata());
        assert_eq!(doc["name"], "core-kit");
        assert_eq!(doc["version"], "1.42.0");
        let sdk = &doc["sdk"];
        assert_eq!(sdk["name"], "bottlerocket-sdk");
        assert_eq!(sdk["vendor"], "bottlerocket");
        assert_eq!(sdk["version"], "0.76.0");
        let kit = doc["kit"].as_array().expect("kit array");
        assert_eq!(kit.len(), 1);
        assert_eq!(kit[0]["name"], "base-kit");
        assert_eq!(kit[0]["version"], "1.0.0");
        // No `packages` key: the label document doesn't carry it and
        // we don't synthesize one here.
        assert!(doc.get("packages").is_none());
    }

    fn sample_source(platform: Option<Platform>) -> KitImageSource {
        KitImageSource {
            origin: Origin::Registry {
                uri: "public.ecr.aws/bottlerocket/core-kit:v1.42.0".to_string(),
                digest: Digest::builder().update(b"aabbccdd").build(),
            },
            platform,
        }
    }

    /// A `Twoliter.lock` digest stands in for the merkle digest in the id.
    #[tokio::test]
    async fn twoliter_digest_identifies_the_source() {
        let digest = "47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=".to_string();
        let src = KitImageSource {
            origin: Origin::Twoliter {
                uri: "public.ecr.aws/bottlerocket/core-kit:v1.42.0".to_string(),
                digest: digest.clone(),
            },
            platform: None,
        };
        let id = src.get_unique_id().await.expect("id");
        assert_eq!(
            *id.digest(),
            crate::source::twoliter_image::id_digest(&digest).unwrap()
        );
    }

    /// Two `KitImageSource`s pointing at the same registry image but
    /// targeting different arches must produce distinct `Id`s, or the
    /// local storage cache would key both entries the same and reuse
    /// one arch's mirrored layers for the other arch.
    #[tokio::test]
    async fn get_unique_id_separates_per_arch() {
        let amd = sample_source(Some(twoliter_arch_to_oci_platform("x86_64")));
        let arm = sample_source(Some(twoliter_arch_to_oci_platform("aarch64")));
        let amd_id = amd.get_unique_id().await.expect("amd id");
        let arm_id = arm.get_unique_id().await.expect("arm id");
        assert_eq!(amd_id.arch().as_deref(), Some("x86_64"));
        assert_eq!(arm_id.arch().as_deref(), Some("aarch64"));
        assert_ne!(amd_id, arm_id);
        // Same underlying merkle digest — arch is the discriminator.
        assert_eq!(amd_id.digest(), arm_id.digest());
    }

    /// When no `platform` is set on the source, we still tag the Id
    /// with the host arch — so a source that omits `platform`
    /// entirely still produces a distinct Id from one explicitly
    /// targeting the *other* arch.
    #[tokio::test]
    async fn get_unique_id_defaults_to_host_arch() {
        let src = sample_source(None);
        let id = src.get_unique_id().await.expect("id");
        // Host arch depends on the test machine; assert it's one of
        // the recognized OCI-to-twoliter mappings rather than pinning
        // a specific value.
        let arch = id.arch().expect("arch tag present");
        assert!(
            matches!(arch.as_str(), "x86_64" | "aarch64"),
            "unexpected host arch tag: {arch}"
        );
    }

    /// OCI ↔ twoliter arch translation must round-trip for the two
    /// arches Bottlerocket actually supports, and preserve unknown
    /// values verbatim so a config typo surfaces at use-time rather
    /// than silently becoming one of the known values.
    #[test]
    fn arch_translation_round_trips() {
        for (twoliter, oci) in [("x86_64", "amd64"), ("aarch64", "arm64")] {
            let platform = twoliter_arch_to_oci_platform(twoliter);
            assert_eq!(platform.architecture, oci);
            assert_eq!(platform.os, "linux");
            assert_eq!(oci_to_twoliter_arch(&platform), twoliter);
        }
        // Unknown arches pass through so the resulting error is
        // legible ("unknown arch riscv64") instead of a silent
        // reinterpretation.
        let weird = Platform::builder()
            .os("linux")
            .architecture("riscv64")
            .build();
        assert_eq!(oci_to_twoliter_arch(&weird), "riscv64");
    }

    /// Tarball layer types must map to `MediaType::Tar(_)` with the
    /// matching compression; unknown types must return `None` so the
    /// caller surfaces an error instead of silently pretending a
    /// non-archive is an archive.
    #[test]
    fn map_layer_compression_covers_expected_variants() {
        assert_eq!(
            map_layer_compression(&OciMediaType::Layer(OciCompression::Gzip)),
            Some(Compression::Gzip)
        );
        assert_eq!(
            map_layer_compression(&OciMediaType::Layer(OciCompression::Zstd)),
            Some(Compression::Zstd)
        );
        assert_eq!(
            map_layer_compression(&OciMediaType::Layer(OciCompression::None)),
            Some(Compression::None)
        );
        assert_eq!(
            map_layer_compression(&OciMediaType::DockerImageRootfs(OciCompression::Gzip)),
            Some(Compression::Gzip)
        );
        assert_eq!(map_layer_compression(&OciMediaType::Config), None);
        assert_eq!(map_layer_compression(&OciMediaType::Manifest), None);
        assert_eq!(map_layer_compression(&OciMediaType::ImageIndex), None);
    }
}
