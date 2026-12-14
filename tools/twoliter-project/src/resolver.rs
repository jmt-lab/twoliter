//! Registry access for resolving and fetching kit and SDK images.

use anyhow::{Context, Result};
use async_trait::async_trait;
use olpc_cjson::CanonicalFormatter;
use serde::Serialize;
use std::collections::HashMap;
use std::fmt::Debug;
use std::path::Path;

/// Reads image manifests and configs from a registry and pulls images to disk.
///
/// twoliter implements this with `krane`; pint brings its own implementation. Lock digests are
/// computed over the canonical JSON form of the manifest (see [`canonical_manifest`]), so every
/// implementation yields the same `Twoliter.lock`.
#[async_trait]
pub trait ImageResolver: Debug + Send + Sync {
    /// Fetches the raw JSON manifest (or manifest list) for `uri`.
    async fn get_manifest(&self, uri: &str) -> Result<Vec<u8>>;

    /// Fetches the labels from the image config of `uri`.
    async fn get_config_labels(&self, uri: &str) -> Result<HashMap<String, String>>;

    /// Pulls `uri` to `path` as an OCI archive.
    async fn pull_oci_image(&self, path: &Path, uri: &str) -> Result<()>;
}

/// Fetches the manifest for `uri` and re-serializes it as canonical JSON.
///
/// Canonicalizing is idempotent, so this is safe on a resolver that already canonicalizes.
pub(crate) async fn canonical_manifest(resolver: &dyn ImageResolver, uri: &str) -> Result<Vec<u8>> {
    let manifest_bytes = resolver.get_manifest(uri).await?;
    canonicalize_json(&manifest_bytes)
}

/// The digest `Twoliter.lock` records for an image: the base64 of the SHA-256 of the canonical
/// JSON form of its raw manifest (list).
pub fn manifest_digest(raw_manifest: &[u8]) -> Result<String> {
    use base64::Engine;
    use sha2::Digest;
    let canonical = canonicalize_json(raw_manifest)?;
    let digest = sha2::Sha256::digest(canonical.as_slice());
    Ok(base64::engine::general_purpose::STANDARD.encode(digest))
}

fn canonicalize_json(bytes: &[u8]) -> Result<Vec<u8>> {
    let manifest_object: serde_json::Value =
        serde_json::from_slice(bytes).context("Failed to deserialize image manifest")?;
    let mut canonicalized = Vec::new();
    let mut ser =
        serde_json::Serializer::with_formatter(&mut canonicalized, CanonicalFormatter::new());
    manifest_object
        .serialize(&mut ser)
        .context("Failed to canonicalize image manifest")?;
    Ok(canonicalized)
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn canonicalize_sorts_keys_and_strips_whitespace() {
        let raw = br#"{ "b": 1,
            "a": {"d": [1, 2], "c": "x"} }"#;
        assert_eq!(
            canonicalize_json(raw).unwrap(),
            br#"{"a":{"c":"x","d":[1,2]},"b":1}"#
        );
    }

    #[test]
    fn manifest_digest_ignores_formatting() {
        let a = manifest_digest(br#"{"b": 1, "a": 2}"#).unwrap();
        let b = manifest_digest(br#"{"a":2,"b":1}"#).unwrap();
        assert_eq!(a, b);
        // base64(sha256("{\"a\":2,\"b\":1}"))
        assert_eq!(a.len(), 44);
        assert!(manifest_digest(b"not json").is_err());
    }

    #[test]
    fn canonicalize_is_idempotent() {
        let raw = br#"{"schemaVersion": 2, "manifests": [{"digest": "sha256:ab", "size": 3}]}"#;
        let once = canonicalize_json(raw).unwrap();
        assert_eq!(canonicalize_json(&once).unwrap(), once);
    }
}
