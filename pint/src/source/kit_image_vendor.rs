//! `kit-image` vendor: exposes a Bottlerocket OCI registry as an edo
//! [`Vendor`](edo::source::Vendor). Mirrors edo-core's `ImageVendor` for
//! tag/version discovery and merkle-digest resolution, but with two
//! kit-specific behaviours layered on top of the underlying registry:
//!
//! * [`VendorImpl::get_options`] filters candidate tags to those whose
//!   image config carries the [`KIT_METADATA_LABEL`] metadata label.
//!   This prevents non-kit images (e.g. the SDK) from being surfaced as
//!   kit candidates when the same registry hosts both kit and non-kit
//!   artifacts, which would otherwise cause resolvo to see the same
//!   version numbers under both the kit and SDK vendors and pick a
//!   nonsense assignment.
//! * [`VendorImpl::get_dependencies`] decodes the same label and
//!   surfaces the kit's transitive SDK + kit requirements to resolvo.

use async_trait::async_trait;
use edo::context::{Addr, Context, Element, FromElement};
use edo::source::{SourceResult, VendorImpl};
use futures::stream::{self, StreamExt};
use ocilot::index::Index;
use ocilot::models::{ErrorCode, ErrorResponse};
use ocilot::registry::Registry;
use ocilot::repository::Repository;
use ocilot::uri::{Reference, RegistryUri, Uri};
use semver::{Version, VersionReq};
use serde_json::json;
use sha2_0_11::{Digest, Sha256};
use snafu::{OptionExt, ResultExt};
use std::collections::{HashMap, HashSet};
use std::str::FromStr;
use std::time::Duration;

/// Maximum concurrent kit-metadata probes against a single registry.
///
/// Sized to stay well under ECR Public's per-source request budget; a
/// higher value trades discovery latency for a much higher chance of
/// rate-limit-driven false negatives.
const MAX_CONCURRENT_METADATA_PROBES: usize = 4;

/// Number of times a transiently failing registry request is retried
/// before its error is returned.
const RATE_LIMIT_RETRIES: usize = 4;

/// Initial retry delay after a transient failure; doubled after each
/// subsequent failure (capped at [`RATE_LIMIT_MAX_DELAY`]).
const RATE_LIMIT_INITIAL_DELAY: Duration = Duration::from_millis(250);

/// Upper bound on the exponential backoff delay so a very heavy repo
/// can't stretch discovery past a reasonable ceiling.
const RATE_LIMIT_MAX_DELAY: Duration = Duration::from_secs(4);

use super::kit_image::{KIT_METADATA_LABEL, KitMetadata};

#[derive(serde::Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
struct KitImageVendorOptions {
    /// Base registry URI (e.g. `public.ecr.aws/bottlerocket`).
    uri: String,
    /// Optional friendly name for diagnostics; unused today but reserved
    /// so `[vendor.<name>]` can carry the twoliter vendor label into
    /// diagnostics without a downstream break.
    #[serde(default)]
    #[allow(dead_code)]
    name: Option<String>,
    /// Images pinned by an override, by name, with the pinned version. They are not resolved,
    /// so they are left out of kit dependencies.
    #[serde(default)]
    pinned: HashMap<String, Version>,
    /// Repositories by kit name, for kits a per-image override redirects. Other kits are read
    /// from the repository of their name.
    #[serde(default)]
    repos: HashMap<String, String>,
}

/// A vendor that serves Bottlerocket kits from an OCI registry.
pub struct KitImageVendor {
    registry: Registry,
    pinned: HashMap<String, Version>,
    repos: HashMap<String, String>,
}

// `Registry` from `ocilot` is `!Send`/`!Sync` conservatively but its
// interior state is only touched behind async locks; matches the manual
// impls edo-core uses for `ImageVendor`.
unsafe impl Send for KitImageVendor {}
unsafe impl Sync for KitImageVendor {}

#[async_trait]
impl FromElement for KitImageVendor {
    type Error = error::Error;

    async fn new(element: &Element, _ctx: &Context) -> Result<Self, error::Error> {
        let options: KitImageVendorOptions = element.get()?;
        let registry_uri = RegistryUri::from_str(&options.uri).context(error::OciSnafu)?;
        Ok(Self {
            registry: Registry::new(&registry_uri)
                .await
                .context(error::OciSnafu)?,
            pinned: options.pinned,
            repos: options.repos,
        })
    }
}

#[async_trait]
impl VendorImpl for KitImageVendor {
    async fn get_options(&self, name: &str) -> SourceResult<HashSet<Version>> {
        // 1. Enumerate all semver-shaped tags in the repo, tolerating an
        //    optional `v` prefix (Bottlerocket kits are published as
        //    `vX.Y.Z`, but semver-parseable bare tags are accepted too).
        let repo = Repository::new(&self.registry, self.repo(name));
        let mut candidates: HashSet<Version> = HashSet::new();
        for tag in repo.tags().await.context(error::OciSnafu)? {
            let stag = tag.strip_prefix('v').unwrap_or(tag.as_str());
            if let Ok(version) = Version::parse(stag) {
                candidates.insert(version);
            }
        }

        // 2. Filter to versions whose image config carries the kit
        //    metadata label. Non-kit images (e.g. the SDK, which shares
        //    the same registry in the common Bottlerocket setup) parse
        //    as valid semver tags but must NOT be reported as kit
        //    candidates: otherwise resolvo would see the same versions
        //    under both the `kit-image` and `image` vendors and could
        //    pick an SDK version as a kit resolution.
        //
        //    Fanned out with [`MAX_CONCURRENT_METADATA_PROBES`] in-flight
        //    at a time to keep discovery latency close to the single-image
        //    case without tripping the registry's rate limiter (ECR Public
        //    returns `TOOMANYREQUESTS` under an unbounded fanout, which
        //    silently dropped tags and made resolution non-deterministic).
        //    A registry error fails discovery: dropping the tag instead would let a transient
        //    failure resolve, and lock, an older kit.
        let probes: Vec<(Version, Result<bool, error::Error>)> = stream::iter(candidates)
            .map(|version| async move {
                let has_label = self.has_kit_metadata(name, &version).await;
                (version, has_label)
            })
            .buffer_unordered(MAX_CONCURRENT_METADATA_PROBES)
            .collect()
            .await;
        let mut versions = HashSet::new();
        for (version, has_label) in probes {
            if has_label? {
                versions.insert(version);
            }
        }
        Ok(versions)
    }

    async fn resolve(&self, name: &str, version: &Version) -> SourceResult<Element> {
        let (uri, index) = self.require_index(name, version).await?;
        let mut hasher = Sha256::new();
        for manifest in index.manifests().iter() {
            hasher.update(manifest.digest().as_bytes());
        }
        let digest = hex::encode(hasher.finalize().as_slice());
        Ok(Element::builder()
            .addr(Addr::parse(name)?)
            .kind("kit-image")
            .config([
                ("uri".to_string(), json!(uri.to_string())),
                ("ref".to_string(), json!(digest)),
            ])
            .build())
    }

    async fn get_dependencies(
        &self,
        name: &str,
        version: &Version,
    ) -> SourceResult<Option<HashMap<String, VersionReq>>> {
        // Fetch the manifest list and the first image's config blob. An image without the label
        // has no known deps (Ok(None)), matching edo-core's behaviour for non-edo artifacts,
        // with a warning so misconfigured images are visible. Registry errors and an
        // undecodable label fail: dropping the kit's SDK and kit pins would resolve it
        // against versions it was not built with.
        let (uri, index) = self.require_index(name, version).await?;
        let image = match retry_transient(|| index.fetch_image(&uri, None))
            .await
            .context(error::OciSnafu)?
        {
            Some(image) => image,
            None => {
                tracing::warn!(
                    subsystem = "vendor",
                    component = "kit-image",
                    %name,
                    %version,
                    "kit image has no platform-selectable manifest",
                );
                return Ok(None);
            }
        };
        let config = retry_transient(|| image.fetch_config(&uri))
            .await
            .context(error::OciSnafu)?;
        let label = match config.config.labels.get(KIT_METADATA_LABEL) {
            Some(label) => label,
            None => {
                tracing::warn!(
                    subsystem = "vendor",
                    component = "kit-image",
                    %name,
                    %version,
                    label = KIT_METADATA_LABEL,
                    "kit image is missing metadata label; treating as no deps",
                );
                return Ok(None);
            }
        };
        let metadata = KitMetadata::from_label(label).map_err(|source| error::Error::Metadata {
            name: name.to_string(),
            version: version.clone(),
            source: Box::new(source),
        })?;

        // Every referenced kit + the SDK is pinned to its exact version, except images an
        // override pins, which the resolver does not see.
        let mut deps: HashMap<String, VersionReq> = HashMap::new();
        for dep in std::iter::once(&metadata.sdk).chain(&metadata.kit) {
            if let Some(pinned) = self.pinned.get(&dep.name) {
                if *pinned != dep.version {
                    tracing::warn!(
                        subsystem = "vendor",
                        component = "kit-image",
                        %name,
                        %version,
                        "kit was built with {}@{}, but an override pins {}@{pinned}",
                        dep.name,
                        dep.version,
                        dep.name,
                    );
                }
                continue;
            }
            let req = VersionReq::parse(&format!("={}", dep.version))
                .expect("`=<semver>` is always a valid VersionReq");
            deps.insert(dep.name.clone(), req);
        }
        Ok(Some(deps))
    }
}

impl KitImageVendor {
    /// The repository kit `name` is read from.
    fn repo<'a>(&'a self, name: &'a str) -> &'a str {
        self.repos.get(name).map(String::as_str).unwrap_or(name)
    }

    /// Report whether `<name>@<version>` looks like a Bottlerocket kit
    /// image by probing for the [`KIT_METADATA_LABEL`] label on its
    /// platform-selected image config.
    ///
    /// Only real negative answers are `false`: no manifest for the tag, a
    /// tag that is not an image index, an index without images, or a
    /// config without the label. Registry errors are returned (after
    /// [`retry_transient`]) so a flaky registry fails discovery instead of
    /// silently dropping versions.
    async fn has_kit_metadata(&self, name: &str, version: &Version) -> Result<bool, error::Error> {
        let (uri, index) = match self.fetch_index(name, version).await {
            Ok(Some(pair)) => pair,
            Ok(None) => return Ok(false),
            Err(error::Error::Oci {
                source: ocilot::error::Error::BodyDeserialize { .. },
            }) => return Ok(false),
            Err(err) => return Err(err),
        };
        let image = match retry_transient(|| index.fetch_image(&uri, None))
            .await
            .context(error::OciSnafu)?
        {
            Some(image) => image,
            None => return Ok(false),
        };
        let config = retry_transient(|| image.fetch_config(&uri))
            .await
            .context(error::OciSnafu)?;
        Ok(config.config.labels.contains_key(KIT_METADATA_LABEL))
    }

    /// Fetch the manifest index for `<name>@<version>`, or `None` when
    /// neither tag exists. Tries the bare version tag first and falls back
    /// to a `v`-prefixed tag, matching edo-core's `ImageVendor::resolve`
    /// behaviour. Transient registry responses are retried with
    /// exponential backoff so a concurrent discovery fanout doesn't
    /// produce false negatives.
    async fn fetch_index(
        &self,
        name: &str,
        version: &Version,
    ) -> Result<Option<(Uri, Index)>, error::Error> {
        for tag in [version.to_string(), format!("v{version}")] {
            let uri = Uri::builder()
                .registry(self.registry.clone())
                .repository(self.repo(name))
                .reference(Reference::Tag(tag))
                .build();
            match retry_transient(|| Index::fetch(&uri)).await {
                Ok(index) => return Ok(Some((uri, index))),
                Err(err) if is_not_found(&err) => {}
                Err(source) => return Err(error::Error::Oci { source }),
            }
        }
        Ok(None)
    }

    /// [`Self::fetch_index`] for a version the vendor offered: a missing tag is an error.
    async fn require_index(&self, name: &str, version: &Version) -> SourceResult<(Uri, Index)> {
        let found = self.fetch_index(name, version).await?;
        Ok(found.context(error::VendedSnafu {
            name: name.to_string(),
            version: version.clone(),
        })?)
    }
}

/// The error responses a fetch entry point carries, if any.
fn error_response(err: &ocilot::error::Error) -> Option<&ErrorResponse> {
    match err {
        ocilot::error::Error::FetchIndex { reason }
        | ocilot::error::Error::FetchManifest { reason }
        | ocilot::error::Error::FetchBlob { reason }
        | ocilot::error::Error::ListTags { reason }
        | ocilot::error::Error::ListRepos { reason } => Some(reason),
        _ => None,
    }
}

/// The HTTP status ocilot records when a registry error has no JSON body.
fn http_status(info: &ocilot::models::ErrorInfo) -> Option<u16> {
    info.message
        .as_deref()?
        .strip_prefix("HTTP ")?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

/// Return `true` if `err` says the manifest or repository does not exist.
fn is_not_found(err: &ocilot::error::Error) -> bool {
    error_response(err).is_some_and(|r| {
        r.errors.iter().any(|e| {
            matches!(
                e.code,
                ErrorCode::ManifestUnknown | ErrorCode::NameUnknown | ErrorCode::BlobUnknown
            ) || http_status(e) == Some(404)
        })
    })
}

/// Return `true` if `err` is worth retrying: a rate limit, a 5xx response, or a failed request.
fn is_transient(err: &ocilot::error::Error) -> bool {
    matches!(
        err,
        ocilot::error::Error::Request { .. } | ocilot::error::Error::ResponseDeserialize { .. }
    ) || is_rate_limited(err)
        || error_response(err).is_some_and(|r| {
            r.errors
                .iter()
                .any(|e| http_status(e).is_some_and(|s| (500..600).contains(&s)))
        })
}

/// Return `true` if `err` is a rate-limit response from the OCI
/// registry, i.e. any of its `errors[]` carry
/// `ErrorCode::TooManyRequests`.
///
/// Different fetch entry points wrap the response in different variants
/// (`FetchIndex`, `FetchManifest`, `FetchBlob`, `ListTags`, `ListRepos`),
/// so we match by structure rather than by variant to stay stable as
/// ocilot grows.
fn is_rate_limited(err: &ocilot::error::Error) -> bool {
    error_response(err).is_some_and(|r| {
        r.errors
            .iter()
            .any(|e| matches!(e.code, ErrorCode::TooManyRequests))
    })
}

/// Retry `op` with exponential backoff while the OCI registry keeps
/// failing transiently ([`is_transient`]).
///
/// Other errors, and success, return immediately. After
/// [`RATE_LIMIT_RETRIES`] transient failures the last error is
/// surfaced to the caller unchanged.
async fn retry_transient<F, Fut, T>(mut op: F) -> ocilot::Result<T>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = ocilot::Result<T>>,
{
    let mut delay = RATE_LIMIT_INITIAL_DELAY;
    for attempt in 0..=RATE_LIMIT_RETRIES {
        match op().await {
            Ok(value) => return Ok(value),
            Err(err) => {
                if attempt < RATE_LIMIT_RETRIES && is_transient(&err) {
                    tracing::debug!(
                        subsystem = "vendor",
                        component = "kit-image",
                        attempt,
                        delay_ms = delay.as_millis() as u64,
                        error = %err,
                        "registry request failed transiently; backing off",
                    );
                    tokio::time::sleep(delay).await;
                    delay = std::cmp::min(delay.saturating_mul(2), RATE_LIMIT_MAX_DELAY);
                    continue;
                }
                return Err(err);
            }
        }
    }
    unreachable!("retry_transient loop exited without returning")
}

pub mod error {
    use semver::Version;
    use snafu::Snafu;

    use edo::{
        context::{Addr, ContextError},
        source::SourceError,
    };

    #[derive(Debug, Snafu)]
    #[snafu(visibility(pub))]
    pub enum Error {
        #[snafu(transparent)]
        Context {
            #[snafu(source(from(ContextError, Box::new)))]
            source: Box<ContextError>,
        },
        #[snafu(display("invalid kit-image vendor at {addr}: {source}"))]
        Invalid {
            addr: Addr,
            source: serde_json::Error,
        },
        #[snafu(display("io error occured interacting with oci registry: {source}"))]
        Io { source: std::io::Error },
        #[snafu(display("failed to interact with oci registry: {source}"))]
        Oci { source: ocilot::error::Error },
        #[snafu(display("could not find a kit image matching {name}@{version}"))]
        Vended { name: String, version: Version },
        #[snafu(display("kit image {name}@{version} has invalid kit metadata: {source}"))]
        Metadata {
            name: String,
            version: Version,
            source: Box<crate::source::kit_image::error::Error>,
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
mod tests {
    use super::*;
    use ocilot::models::{ErrorInfo, ErrorResponse};

    fn rate_limit_response() -> ErrorResponse {
        ErrorResponse {
            errors: vec![ErrorInfo {
                code: ErrorCode::TooManyRequests,
                message: Some("Rate exceeded".to_string()),
                detail: None,
            }],
        }
    }

    fn not_found_response() -> ErrorResponse {
        ErrorResponse {
            errors: vec![ErrorInfo {
                code: ErrorCode::ManifestUnknown,
                message: None,
                detail: None,
            }],
        }
    }

    #[test]
    fn is_rate_limited_detects_manifest_rate_limit() {
        let err = ocilot::error::Error::FetchManifest {
            reason: rate_limit_response(),
        };
        assert!(is_rate_limited(&err));
    }

    #[test]
    fn is_rate_limited_detects_index_rate_limit() {
        let err = ocilot::error::Error::FetchIndex {
            reason: rate_limit_response(),
        };
        assert!(is_rate_limited(&err));
    }

    #[test]
    fn is_rate_limited_ignores_other_error_codes() {
        let err = ocilot::error::Error::FetchManifest {
            reason: not_found_response(),
        };
        assert!(!is_rate_limited(&err));
    }

    #[test]
    fn is_rate_limited_ignores_unrelated_error_variants() {
        // A non-response-carrying variant must not be misclassified as
        // rate-limited even though the underlying transport may have
        // been overloaded.
        let err = ocilot::error::Error::ContentLengthMissing;
        assert!(!is_rate_limited(&err));
    }

    /// `retry_transient` must retry while `TOOMANYREQUESTS` responses
    /// keep coming, and stop as soon as another outcome (success or a
    /// different error) is produced.
    #[tokio::test]
    async fn retry_transient_retries_then_succeeds() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let calls = AtomicUsize::new(0);
        let result: ocilot::Result<u32> = retry_transient(|| {
            let n = calls.fetch_add(1, Ordering::SeqCst);
            async move {
                if n < 2 {
                    Err(ocilot::error::Error::FetchManifest {
                        reason: ErrorResponse {
                            errors: vec![ErrorInfo {
                                code: ErrorCode::TooManyRequests,
                                message: None,
                                detail: None,
                            }],
                        },
                    })
                } else {
                    Ok(42)
                }
            }
        })
        .await;
        assert_eq!(result.ok(), Some(42));
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn classifies_not_found_and_transient_errors() {
        let http = |status: &str| ocilot::error::Error::FetchManifest {
            reason: ErrorResponse {
                errors: vec![ErrorInfo {
                    code: ErrorCode::Unsupported,
                    message: Some(format!("HTTP {status}")),
                    detail: None,
                }],
            },
        };
        let unknown = ocilot::error::Error::FetchManifest {
            reason: not_found_response(),
        };
        assert!(is_not_found(&unknown));
        assert!(is_not_found(&http("404 Not Found")));
        assert!(!is_not_found(&http("503 Service Unavailable")));
        assert!(is_transient(&http("503 Service Unavailable")));
        assert!(is_transient(&ocilot::error::Error::FetchIndex {
            reason: rate_limit_response(),
        }));
        assert!(!is_transient(&unknown));
        assert!(!is_transient(&http("401 Unauthorized")));
    }

    /// Non-transient errors must NOT trigger a retry; the caller sees
    /// them on the first attempt.
    #[tokio::test]
    async fn retry_transient_bubbles_other_errors_immediately() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let calls = AtomicUsize::new(0);
        let result: ocilot::Result<u32> = retry_transient(|| {
            calls.fetch_add(1, Ordering::SeqCst);
            async move {
                Err(ocilot::error::Error::FetchManifest {
                    reason: not_found_response(),
                })
            }
        })
        .await;
        assert!(matches!(
            result,
            Err(ocilot::error::Error::FetchManifest { .. })
        ));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
}
