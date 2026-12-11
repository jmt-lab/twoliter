//! The `lookaside` source: one external file, fetched by sha512 from the lookaside cache with
//! a fallback to its upstream URL.
//!
//! The HTTP lookaside is named as buildsys names it (`buildsys::lookaside`), and
//! `force-upstream` skips it. An S3 lookaside is an edo source cache instead
//! (`//edo-source-cache/lookaside`), which edo consults for every source by id before fetching.
//! Each URL is fetched by edo-core's `remote` source, which verifies the digest.

use crate::lower::wire::LookasideConfig;
use crate::model::Lookaside;
use async_trait::async_trait;
use buildsys::lookaside::{external_file_name, lookaside_url};
use edo::context::{Context, Element, FromElement, Log};
use edo::source::{Source, SourceImpl, SourceResult};
use edo::storage::{Artifact, Digest, Id, Storage};
use serde_json::json;
use snafu::{ResultExt, Snafu};
use std::collections::BTreeMap;

#[derive(Debug, Snafu)]
#[snafu(visibility(pub(crate)))]
pub enum Error {
    #[snafu(display("invalid lookaside source {addr}: {source}"))]
    Config {
        addr: String,
        source: Box<edo::context::ContextError>,
    },

    #[snafu(display("external file {url}: {source}"))]
    Name {
        url: String,
        source: buildsys::lookaside::Error,
    },

    #[snafu(display("invalid lookaside URL '{url}': {source}"))]
    Url {
        url: String,
        source: url::ParseError,
    },

    #[snafu(display("invalid sha512 '{sha512}': {source}"))]
    Digest {
        sha512: String,
        source: edo::storage::StorageError,
    },

    #[snafu(display("failed to add the fetch of {url}: {source}"))]
    Remote {
        url: String,
        source: Box<edo::context::ContextError>,
    },

    #[snafu(display("failed to fetch {name} from {}: {errors}", urls.join(", ")))]
    Fetch {
        name: String,
        urls: Vec<String>,
        errors: String,
    },
}

impl From<Error> for edo::source::SourceError {
    fn from(value: Error) -> Self {
        Self::Implementation {
            source: Box::new(value),
        }
    }
}

impl From<Error> for edo::context::ContextError {
    fn from(value: Error) -> Self {
        Self::Component {
            source: Box::new(value),
        }
    }
}

pub struct LookasideSource {
    name: String,
    digest: Digest,
    /// The URLs to try in order, each with the `remote` source that fetches it.
    candidates: Vec<(String, Source)>,
}

#[async_trait]
impl FromElement for LookasideSource {
    type Error = Error;

    async fn new(element: &Element, ctx: &Context) -> Result<Self, Error> {
        let cfg: LookasideConfig = element.get().map_err(Box::new).context(ConfigSnafu {
            addr: element.addr.to_string(),
        })?;
        let file = &cfg.file;
        let name = external_file_name(file)
            .context(NameSnafu { url: &file.url })?
            .to_string_lossy()
            .into_owned();
        let digest =
            Digest::try_from(format!("sha512:{}", file.sha512).as_str()).context(DigestSnafu {
                sha512: &file.sha512,
            })?;

        let mut urls = Vec::new();
        if let Some(Lookaside::Http { url }) = &cfg.lookaside
            && !file.force_upstream.unwrap_or(false)
        {
            let base = url::Url::parse(url).context(UrlSnafu { url })?;
            let cached =
                lookaside_url(&base, &name, &file.sha512).context(NameSnafu { url: &file.url })?;
            urls.push(cached.to_string());
        }
        urls.push(file.url.clone());

        let mut candidates = Vec::new();
        for (i, url) in urls.into_iter().enumerate() {
            let at = element.addr.join(
                &edo::context::Addr::parse(&format!("fetch-{i}"))
                    .map_err(Box::new)
                    .context(RemoteSnafu { url: &url })?,
            );
            let remote = Element::builder()
                .addr(at)
                .kind("remote")
                .config(BTreeMap::from([
                    ("url".to_string(), json!(url)),
                    ("ref".to_string(), json!(format!("sha512:{}", file.sha512))),
                    ("out".to_string(), json!(name)),
                ]))
                .build();
            let source = ctx
                .add_source(&remote)
                .await
                .map_err(Box::new)
                .context(RemoteSnafu { url: &url })?;
            candidates.push((url, source));
        }
        Ok(Self {
            name,
            digest,
            candidates,
        })
    }
}

#[async_trait]
impl SourceImpl for LookasideSource {
    async fn get_unique_id(&self) -> SourceResult<Id> {
        Ok(Id::builder()
            .name(self.name.clone())
            .digest(self.digest.clone())
            .build())
    }

    async fn fetch(&self, log: &Log, storage: &Storage) -> SourceResult<Artifact> {
        let id = self.get_unique_id().await?;
        let mut errors = Vec::new();
        for (url, source) in &self.candidates {
            match source.fetch(log, storage).await {
                Ok(fetched) => {
                    // Store the same layers under this source's id, which does not depend on
                    // where the file came from.
                    let mut config = fetched.config().clone();
                    *config.id_mut() = id.clone();
                    let artifact = Artifact::builder()
                        .media_type(fetched.media_type().clone())
                        .config(config)
                        .layers(fetched.layers().clone())
                        .build();
                    storage.safe_save(&artifact).await?;
                    return Ok(artifact);
                }
                Err(e) => {
                    tracing::warn!("failed to fetch {} from {url}: {e}", self.name);
                    errors.push(format!("{url}: {e}"));
                }
            }
        }
        Err(Error::Fetch {
            name: self.name.clone(),
            urls: self.candidates.iter().map(|(u, _)| u.clone()).collect(),
            errors: errors.join("; "),
        }
        .into())
    }
}
