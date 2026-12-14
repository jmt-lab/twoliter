//! `image-alias` vendor: edo-core's `image` vendor, reading some images from a repository other
//! than their name. Lowering uses it for an SDK that a per-image override renames.

use async_trait::async_trait;
use edo::context::{Context, Element, FromElement};
use edo::source::{SourceResult, VendorImpl};
use edo_core::vendor::ImageVendor;
use edo_core::vendor::oci::error::Error;
use semver::{Version, VersionReq};
use serde_json::json;
use std::collections::{HashMap, HashSet};

#[derive(serde::Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
struct Options {
    /// The registry, as for the `image` vendor.
    uri: String,
    /// Repositories by image name.
    repos: HashMap<String, String>,
}

/// An `image` vendor with repository aliases.
pub struct ImageAliasVendor {
    inner: ImageVendor,
    repos: HashMap<String, String>,
}

impl ImageAliasVendor {
    fn repo<'a>(&'a self, name: &'a str) -> &'a str {
        self.repos.get(name).map(String::as_str).unwrap_or(name)
    }
}

#[async_trait]
impl FromElement for ImageAliasVendor {
    type Error = Error;

    async fn new(element: &Element, ctx: &Context) -> Result<Self, Error> {
        let options: Options = element.get()?;
        let inner = Element::builder()
            .addr(element.addr.clone())
            .kind("image")
            .config([("uri".to_string(), json!(options.uri))])
            .build();
        Ok(Self {
            inner: ImageVendor::new(&inner, ctx).await?,
            repos: options.repos,
        })
    }
}

#[async_trait]
impl VendorImpl for ImageAliasVendor {
    async fn get_options(&self, name: &str) -> SourceResult<HashSet<Version>> {
        self.inner.get_options(self.repo(name)).await
    }

    async fn resolve(&self, name: &str, version: &Version) -> SourceResult<Element> {
        self.inner.resolve(self.repo(name), version).await
    }

    async fn get_dependencies(
        &self,
        name: &str,
        version: &Version,
    ) -> SourceResult<Option<HashMap<String, VersionReq>>> {
        self.inner.get_dependencies(self.repo(name), version).await
    }
}
