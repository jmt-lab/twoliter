//! Images locked by a legacy `Twoliter.lock`.
//!
//! `Twoliter.lock` records an image digest as the base64 of the SHA-256 of the canonical JSON of
//! its manifest list ([`twoliter_project::manifest_digest`]), not edo's merkle digest of the
//! manifest digests. A source `ref` of the form `twoliter:<base64>` carries that digest: the
//! `kit-image` source accepts it for kits, and the `twoliter-image` source here, the SDK
//! counterpart of edo-core's `image` source, for the SDK.

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use edo::{
    context::{Context, Element, FromElement, Log},
    record,
    source::{SourceImpl, SourceResult},
    storage::{Artifact, Compression, Config, Digest, Id, LayerOptions, MediaType, Storage},
};
use ocilot::{index::Index, models::Platform, oci::OciOptions, progress::SharedProgress, uri::Uri};
use snafu::{ResultExt, ensure};
use std::collections::BTreeSet;

/// The prefix of a `ref` that holds a `Twoliter.lock` digest.
pub const TWOLITER_REF: &str = "twoliter:";

/// The `ref` of an image `Twoliter.lock` locked to `digest`.
pub fn twoliter_ref(digest: &str) -> String {
    format!("{TWOLITER_REF}{digest}")
}

/// The `Twoliter.lock` digest in `reference`, if it is a `twoliter:` ref.
pub fn parse_twoliter_ref(reference: &str) -> Option<&str> {
    reference.strip_prefix(TWOLITER_REF)
}

/// The edo digest that stands for a `Twoliter.lock` digest in an artifact id: the same SHA-256,
/// in edo's notation.
pub fn id_digest(twoliter_digest: &str) -> Result<Digest, error::Error> {
    let bytes = BASE64.decode(twoliter_digest).context(error::Base64Snafu {
        digest: twoliter_digest,
    })?;
    Digest::try_from(format!("sha256:{}", hex::encode(bytes)).as_str())
        .map_err(Box::new)
        .context(error::DigestSnafu {
            digest: twoliter_digest,
        })
}

/// Fails unless the manifest list `index` hashes to the `Twoliter.lock` digest `expected`.
pub fn verify(uri: &str, index: &Index, expected: &str) -> Result<(), error::Error> {
    let raw = index.manifest_bytes().context(error::OciSnafu)?;
    let actual =
        twoliter_project::manifest_digest(&raw).map_err(|e| error::Error::Canonicalize {
            uri: uri.to_string(),
            message: format!("{e:#}"),
        })?;
    ensure!(
        actual == expected,
        error::MismatchSnafu {
            uri,
            actual,
            expected,
        }
    );
    Ok(())
}

#[derive(serde::Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
struct TwoliterImageConfig {
    uri: String,
    #[serde(rename = "ref")]
    reference: String,
    #[serde(default)]
    platform: Option<Platform>,
}

/// The SDK image of a legacy project, fetched as an OCI archive like edo-core's `image` source.
#[derive(Debug, Clone)]
pub struct TwoliterImageSource {
    uri: String,
    digest: String,
    platform: Option<Platform>,
}

#[async_trait]
impl FromElement for TwoliterImageSource {
    type Error = error::Error;

    async fn new(element: &Element, _ctx: &Context) -> Result<Self, error::Error> {
        let cfg: TwoliterImageConfig = element.get()?;
        let digest = parse_twoliter_ref(&cfg.reference)
            .ok_or_else(|| error::Error::Reference {
                reference: cfg.reference.clone(),
            })?
            .to_string();
        Ok(Self {
            uri: cfg.uri,
            digest,
            platform: cfg.platform,
        })
    }
}

#[async_trait]
impl SourceImpl for TwoliterImageSource {
    async fn get_unique_id(&self) -> SourceResult<Id> {
        Ok(Id::builder()
            .name(self.uri.clone())
            .digest(id_digest(&self.digest)?)
            .build())
    }

    async fn fetch(&self, log: &Log, storage: &Storage) -> SourceResult<Artifact> {
        let id = self.get_unique_id().await?;
        let uri = Uri::new(&self.uri).await.context(error::OciSnafu)?;
        let index = Index::fetch(&uri).await.context(error::OciSnafu)?;
        verify(&self.uri, &index, &self.digest)?;

        let mut artifact = Artifact::builder()
            .config(
                Config::builder()
                    .id(id)
                    .provides(BTreeSet::from_iter([self.uri.clone()]))
                    .build(),
            )
            .media_type(MediaType::Manifest)
            .build();
        let writer = storage.safe_start_layer().await?;
        let platform = self.platform.clone().unwrap_or_default();
        record!(
            log,
            "pull",
            "fetching oci archive for image at {} for platform {}",
            uri,
            platform
        );
        index
            .to_oci(
                &uri,
                writer.clone(),
                SharedProgress::none(),
                &OciOptions::builder()
                    .annotate_ref(true)
                    .platform(platform.clone())
                    .build(),
            )
            .await
            .context(error::OciSnafu)?;
        let layer = storage
            .safe_finish_layer(
                &writer,
                &LayerOptions::builder()
                    .media_type(MediaType::Oci(Compression::None))
                    .platform(platform)
                    .build(),
            )
            .await?;
        artifact.layers_mut().push(layer);
        storage.safe_save(&artifact).await?;
        Ok(artifact)
    }
}

pub mod error {
    use edo::context::ContextError;
    use edo::source::SourceError;
    use snafu::Snafu;

    #[derive(Snafu, Debug)]
    #[snafu(visibility(pub))]
    pub enum Error {
        #[snafu(transparent)]
        Context {
            #[snafu(source(from(ContextError, Box::new)))]
            source: Box<ContextError>,
        },
        #[snafu(display(
            "image at {uri} has Twoliter.lock digest '{actual}' when expecting '{expected}'; \
             run `pint update` if the image was republished"
        ))]
        Mismatch {
            uri: String,
            actual: String,
            expected: String,
        },
        #[snafu(display("failed to canonicalize the manifest list of {uri}: {message}"))]
        Canonicalize { uri: String, message: String },
        #[snafu(display("Twoliter.lock digest '{digest}' is not base64: {source}"))]
        Base64 {
            digest: String,
            source: base64::DecodeError,
        },
        #[snafu(display("Twoliter.lock digest '{digest}' is not a SHA-256: {source}"))]
        Digest {
            digest: String,
            source: Box<edo::storage::StorageError>,
        },
        #[snafu(display("twoliter-image `ref` must be `twoliter:<digest>`, not '{reference}'"))]
        Reference { reference: String },
        #[snafu(display("twoliter-image source oci error: {source}"))]
        Oci { source: ocilot::error::Error },
        #[snafu(transparent)]
        Storage {
            #[snafu(source(from(edo::storage::StorageError, Box::new)))]
            source: Box<edo::storage::StorageError>,
        },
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
mod test {
    use super::*;

    #[test]
    fn refs_round_trip() {
        let digest = BASE64.encode([7u8; 32]);
        let reference = twoliter_ref(&digest);
        assert_eq!(parse_twoliter_ref(&reference), Some(digest.as_str()));
        assert_eq!(parse_twoliter_ref("sha256:ab"), None);
        assert_eq!(
            id_digest(&digest).unwrap().to_string(),
            format!("sha256:{}", "07".repeat(32))
        );
        assert!(id_digest("not base64!").is_err());
    }

    #[test]
    fn verify_compares_canonical_digests() {
        let raw = br#"{"schemaVersion": 2, "mediaType": "application/vnd.oci.image.index.v1+json", "manifests": []}"#;
        let index: Index = serde_json::from_slice(raw).unwrap();
        // `Index::fetch` keeps the served bytes; a deserialized index re-serializes, which
        // canonicalizes to the same digest.
        let expected = twoliter_project::manifest_digest(raw).unwrap();
        verify("r/sdk:v1", &index, &expected).unwrap();
        let err = verify("r/sdk:v1", &index, "AAAA").unwrap_err().to_string();
        assert!(err.contains("pint update"), "{err}");
    }
}
