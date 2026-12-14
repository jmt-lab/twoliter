//! `Twoliter.lock` for legacy projects (D13).
//!
//! The loader checks the lock offline against `Twoliter.toml` ([`check`]) and translates it into
//! the model's lock ([`translate`]): the SDK becomes a `twoliter-image` source and each kit a
//! `kit-image` source, both pulled from the image's effective location and verified against the
//! lock's digest (`ref = "twoliter:<digest>"`). [`TwoliterLockStore`] hands that translation to
//! edo, stamped with the project's requirements digest, in `LockMode::Frozen`: edo never
//! resolves a legacy project, and never stores a lock. `pint update` writes `Twoliter.lock` with
//! twoliter's own lock code instead (`twoliter_project::Project::create_lock`).

use crate::lower::{kit_addr, sdk_addr};
use crate::model::{Lock, LockedImage, ProjectModel};
use crate::source::twoliter_image::twoliter_ref;
use async_trait::async_trait;
use edo::context::{Addr, ContextResult, Element, LockStore};
use serde_json::json;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use twoliter_project::{LockFile, LockedImageView, ProjectView};

/// Why a `Twoliter.lock` no longer matches `Twoliter.toml`, or `None` when it does: the SDK, if
/// declared, is locked at its name, vendor, and version, and so is every declared kit, and the
/// lock has no kits when none are declared.
///
/// The lock does not record which kit depends on which, so a lock-only kit is taken to be a
/// dependency of a declared one; a project that still declares kits is not checked for a kit
/// it no longer reaches. `pint update` rewrites the lock from the declared kits.
pub fn check(project: &ProjectView, lock: &LockFile) -> Option<String> {
    let same = |a: &LockedImageView, name: &str, vendor: &str, version: &semver::Version| {
        a.name == name && a.vendor == vendor && a.version == *version
    };
    if let Some(sdk) = &project.sdk
        && !same(&lock.sdk, &sdk.name, &sdk.vendor, &sdk.version)
    {
        return Some(format!(
            "it locks SDK {}-{}@{}, but Twoliter.toml asks for {}-{}@{}",
            lock.sdk.name, lock.sdk.version, lock.sdk.vendor, sdk.name, sdk.version, sdk.vendor
        ));
    }
    for kit in &project.kits {
        if !lock
            .kits
            .iter()
            .any(|l| same(l, &kit.name, &kit.vendor, &kit.version))
        {
            return Some(format!(
                "it does not lock kit {}-{}@{}",
                kit.name, kit.version, kit.vendor
            ));
        }
    }
    if project.kits.is_empty()
        && let Some(kit) = lock.kits.first()
    {
        return Some(format!(
            "it locks kit {}-{}@{}, but Twoliter.toml declares no kits",
            kit.name, kit.version, kit.vendor
        ));
    }
    None
}

/// The model lock for `lock`: each image keyed by its address, pulled from its effective
/// location in `model`. `digest` identifies the lock file's content.
pub fn translate(model: &ProjectModel, lock: &LockFile, digest: String) -> Lock {
    let uri = |image: &LockedImageView| {
        let (registry, repo) = model
            .image_location(&image.vendor, &image.name)
            .unwrap_or_default();
        format!(
            "{}/{repo}:v{}",
            registry.trim_end_matches('/'),
            image.version
        )
    };
    let mut images = BTreeMap::from([(
        sdk_addr(model),
        LockedImage {
            kind: "twoliter-image".to_string(),
            uri: uri(&lock.sdk),
            digest: twoliter_ref(&lock.sdk.digest),
        },
    )]);
    for kit in &lock.kits {
        images.insert(
            kit_addr(&kit.vendor, &kit.name),
            LockedImage {
                kind: "kit-image".to_string(),
                uri: uri(kit),
                digest: twoliter_ref(&kit.digest),
            },
        );
    }
    Lock { digest, images }
}

/// Hands a legacy project's translated `Twoliter.lock` to edo. It never stores: a legacy
/// project resolves through `pint update`, which writes `Twoliter.lock` the way twoliter does.
pub struct TwoliterLockStore {
    path: PathBuf,
    digest: String,
    lock: Option<Lock>,
}

impl TwoliterLockStore {
    /// A store for `model`, whose `lock` the loader translated from `Twoliter.lock` (`None` when
    /// there is none), stamped with the edo `requirements_digest`.
    pub fn new(model: &ProjectModel, requirements_digest: String) -> Self {
        Self {
            path: model.path(super::super::v3::TWOLITER_LOCK),
            digest: requirements_digest,
            lock: model.lock.clone(),
        }
    }

    fn element(addr: &str, image: &LockedImage) -> ContextResult<(Addr, Element)> {
        let addr = Addr::parse(addr)?;
        let element = Element::builder()
            .addr(addr.clone())
            .kind(image.kind.clone())
            .config(BTreeMap::from([
                ("uri".to_string(), json!(image.uri)),
                ("ref".to_string(), json!(image.digest)),
            ]))
            .build();
        Ok((addr, element))
    }
}

#[async_trait]
impl LockStore for TwoliterLockStore {
    async fn load(&self) -> ContextResult<Option<edo::context::Lock>> {
        let Some(lock) = &self.lock else {
            return Ok(None);
        };
        let mut translated = edo::context::Lock::new(self.digest.clone());
        for (addr, image) in &lock.images {
            let (addr, element) = Self::element(addr, image)?;
            translated.content_mut().insert(addr, element);
        }
        Ok(Some(translated))
    }

    async fn store(&self, _lock: &edo::context::Lock) -> ContextResult<()> {
        Err(edo::context::ContextError::LockStore {
            location: self.describe(),
            source: "legacy projects are locked by `pint update`, which writes Twoliter.lock"
                .into(),
        })
    }

    fn describe(&self) -> String {
        format!("{} (run `pint update`)", self.path.display())
    }
}

/// The SHA-256 of the lock file at `path`, hex, as the model lock's digest.
pub fn file_digest(body: &[u8]) -> String {
    use sha2_0_11::{Digest, Sha256};
    hex::encode(Sha256::digest(body))
}

/// Whether `root` has a `Twoliter.lock`.
pub fn exists(root: &Path) -> bool {
    root.join(super::super::v3::TWOLITER_LOCK).is_file()
}
