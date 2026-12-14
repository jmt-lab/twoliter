//! Covers the functionality and implementation of Twoliter.lock which is generated using
//! `twoliter update`. It acts similarly to Cargo.lock as a flattened out representation of all kit
//! and sdk image dependencies with associated digests so twoliter can validate that contents of a kit
//! do not mutate unexpectedly.

/// Contains operations for working with an OCI Archive
mod archive;
/// Covers resolution and validation of a single image dependency in a lock file
mod image;
/// Provides tools for marking artifacts as having been verified against the Twoliter lockfile
mod verification;
/// Implements view models of common OCI manifest and configuration types
mod views;

pub use self::verification::VerificationTagger;

use crate::compatibility::SUPPORTED_TWOLITER_LOCK_SCHEMA_VERSION;
use crate::fs::{create_dir_all, read, write};
use crate::schema_version::SchemaVersion;
use crate::{ImageResolver, Project, ValidIdentifier};
use anyhow::{bail, ensure, Context, Result};
use futures::{stream, StreamExt, TryStreamExt};
use image::{DependencyResolver, LockedImage};
use olpc_cjson::CanonicalFormatter as CanonicalJsonFormatter;
use semver::Version;
use serde::{Deserialize, Serialize};
use std::cmp::PartialEq;
use std::collections::{HashMap, HashSet};
use std::fmt::Debug;
use std::mem::take;
use tokio::fs::read_to_string;
use tracing::{debug, error, info, instrument};

use super::{Locked, ProjectLock, Unlocked};

const TWOLITER_LOCK: &str = "Twoliter.lock";

const CONCURRENT_KIT_EXTRACTIONS: usize = 8;

#[derive(Serialize, Debug)]
struct ExternalKitMetadata {
    sdk: LockedImage,
    #[serde(rename = "kit")]
    kits: Vec<LockedImage>,
    #[serde(default = "Bottlerocket")]
    project_vendor: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Ord, PartialOrd, Serialize, Deserialize, Hash)]
#[serde(rename_all = "kebab-case")]
pub(crate) struct Override {
    pub name: Option<String>,
    pub registry: Option<String>,
}

/// A resolved and locked project SDK, typically from the Twoliter.lock file for a project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LockedSDK(pub LockedImage);

impl AsRef<LockedImage> for LockedSDK {
    fn as_ref(&self) -> &LockedImage {
        &self.0
    }
}

impl LockedSDK {
    /// Loads the locked SDK for the given project.
    ///
    /// Re-resolves the project's SDK to ensure that the lockfile matches the state of the world.
    #[instrument(level = "trace", skip(project))]
    pub(super) async fn load(
        project: &Project<Unlocked>,
        resolver: &dyn ImageResolver,
    ) -> Result<Self> {
        info!("Resolving SDK project reference to check against lock file");
        let current_lock = Lock::current_lock_state(project).await?;
        let resolved_lock = Self::resolve_sdk(project, resolver)
            .await?
            .context("Project does not have explicit SDK image.")?;

        debug!(
            current_sdk=?current_lock.sdk,
            resolved_sdk=?resolved_lock,
            "Comparing resolved SDK to current lock state"
        );
        if &current_lock.sdk != resolved_lock.as_ref() {
            error!(
                current_sdk=?current_lock.sdk,
                resolved_sdk=?resolved_lock,
                "Locked SDK does not match resolved SDK",
            );
            bail!("Changes have occured to Twoliter.toml or the remote SDK image that require an update to Twoliter.lock");
        }

        Ok(resolved_lock)
    }

    /// Creates a project lock referring to only the resolved SDK image from the project.
    ///
    /// Returns `None` if the project does not have an explicit SDK image.
    #[instrument(level = "trace", skip(project))]
    async fn resolve_sdk(
        project: &Project<Unlocked>,
        resolver: &dyn ImageResolver,
    ) -> Result<Option<Self>> {
        debug!("Attempting to resolve workspace SDK");
        let sdk = match project.direct_sdk_image_dep() {
            Some(sdk) => sdk?,
            None => {
                debug!("No explicit SDK image provided");
                return Ok(None);
            }
        };

        debug!(?sdk, "Resolving workspace SDK");
        DependencyResolver::from_image(&sdk)?
            .skip_metadata_retrieval() // SDKs don't have metadata
            .resolve(resolver)
            .await
            .map(|(sdk, _)| Some(Self(sdk)))
    }
}

/// A read-only view of a `Twoliter.lock`, for tools that consume the lock without resolving.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockFile {
    pub sdk: LockedImageView,
    /// Every locked kit, the transitive ones included.
    pub kits: Vec<LockedImageView>,
    pub project_vendor: String,
}

/// One locked image of a [`LockFile`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockedImageView {
    pub name: String,
    pub vendor: String,
    pub version: Version,
    /// The image URI at the vendor's original registry, with its `v<version>` tag. Overrides
    /// change where the image is fetched from, but not this field.
    pub source: String,
    /// The [`manifest_digest`](crate::manifest_digest) of the image's manifest list.
    pub digest: String,
}

impl From<&LockedImage> for LockedImageView {
    fn from(image: &LockedImage) -> Self {
        Self {
            name: image.name.to_string(),
            vendor: image.vendor.to_string(),
            version: image.version.clone(),
            source: image.source.clone(),
            digest: image.digest.clone(),
        }
    }
}

impl LockFile {
    /// Reads and validates the `Twoliter.lock` at `path`, as twoliter does before verifying it.
    pub fn read(path: impl AsRef<std::path::Path>) -> Result<Self> {
        let path = path.as_ref();
        let lock_str = std::fs::read_to_string(path)
            .with_context(|| format!("failed to read lockfile '{}'", path.display()))?;
        let lock = Lock::parse(&lock_str)?;
        Ok(Self {
            sdk: (&lock.sdk).into(),
            kits: lock.kit.iter().map(Into::into).collect(),
            project_vendor: lock.project_vendor,
        })
    }
}

/// Represents the structure of a `Twoliter.lock` lock file.
#[derive(Debug, Clone, Eq, Ord, PartialOrd, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub(crate) struct Lock {
    /// The supported version of the Twoliter.lock format.
    ///
    /// This version is independent of the Twoliter.toml schema version.
    pub schema_version: SchemaVersion<SUPPORTED_TWOLITER_LOCK_SCHEMA_VERSION>,
    /// The resolved bottlerocket sdk
    pub sdk: LockedImage,
    /// Resolved kit dependencies
    pub kit: Vec<LockedImage>,
    /// The project vendor
    pub project_vendor: String,
}

#[allow(dead_code)]
impl Lock {
    #[instrument(level = "trace", skip(project))]
    pub(super) async fn create(
        project: &Project<Unlocked>,
        resolver: &dyn ImageResolver,
    ) -> Result<Self> {
        let lock_file_path = project.project_dir().join(TWOLITER_LOCK);

        info!("Resolving project references to create lock file");
        let lock_state = Self::resolve(project, resolver).await?;
        let lock_str = toml::to_string(&lock_state).context("failed to serialize lock file")?;

        debug!("Writing new lock file to '{}'", lock_file_path.display());
        write(&lock_file_path, lock_str)
            .await
            .context("failed to write lock file")?;
        Ok(lock_state)
    }

    /// Loads the lockfile for the given project.
    ///
    /// Re-resolves the project's dependencies to ensure that the lockfile matches the state of the
    /// world.
    #[instrument(level = "trace", skip(project))]
    pub(super) async fn load(
        project: &Project<Unlocked>,
        resolver: &dyn ImageResolver,
    ) -> Result<Self> {
        info!("Resolving project references to check against lock file");

        let current_lock = Self::current_lock_state(project).await?;
        let resolved_lock = Self::resolve(project, resolver).await?;

        debug!(
            current_lock=?current_lock,
            resolved_lock=?resolved_lock,
            "Comparing resolved lock to current lock state"
        );
        if current_lock != resolved_lock {
            error!(
                current_lock=?current_lock,
                resolved_lock=?resolved_lock,
                "Locked dependencies do not match resolved dependencies"
            );
            bail!("changes have occured to Twoliter.toml or the remote kit images that require an update to Twoliter.lock");
        }

        Ok(resolved_lock)
    }

    /// Returns the state of the lockfile for the given `Project`
    async fn current_lock_state<L: ProjectLock>(project: &Project<L>) -> Result<Self> {
        let lock_file_path = project.project_dir().join(TWOLITER_LOCK);
        ensure!(
            lock_file_path.exists(),
            "Twoliter.lock does not exist, please run `twoliter update` first"
        );
        debug!("Loading existing lockfile '{}'", lock_file_path.display());
        let lock_str = read_to_string(&lock_file_path)
            .await
            .context("failed to read lockfile")?;
        Self::parse(&lock_str)
    }

    /// Deserializes a lockfile and checks that its versions match its sources.
    fn parse(lock_str: &str) -> Result<Self> {
        let lock: Self = toml::from_str(lock_str).context("failed to deserialize lockfile")?;

        lock.validate_version_source_consistency()
            .context("lockfile validation failed")?;

        Ok(lock)
    }

    fn external_kit_metadata(&self) -> ExternalKitMetadata {
        ExternalKitMetadata {
            sdk: self.sdk.clone(),
            kits: self.kit.clone(),
            project_vendor: self.project_vendor.clone(),
        }
    }

    /// Validates that the version and source URI of each locked image in the lockfile are consistent.
    fn validate_version_source_consistency(&self) -> Result<()> {
        Self::validate_locked_image_consistency(&self.sdk)?;

        for kit in &self.kit {
            Self::validate_locked_image_consistency(kit)?;
        }

        Ok(())
    }

    fn validate_locked_image_consistency(image: &LockedImage) -> Result<()> {
        let expected_tag = format!("v{}", image.version);

        let actual_tag = image
            .source
            .rsplit(':')
            .next()
            .context("source URI does not contain a tag (missing ':' separator)")?;

        if actual_tag != expected_tag {
            bail!(
                "Version-source mismatch in lockfile for {}: \
                version field is '{}' but source URI '{}' has tag '{}'. \
                Expected source to end with ':{expected_tag}'. \
                This usually happens when the lockfile was manually edited. \
                You should prevent manually change the twoliter.lock file.",
                image,
                image.version,
                image.source,
                actual_tag
            );
        }
        Ok(())
    }

    /// Fetches all external kits defined in a Twoliter.lock to the build directory
    #[instrument(level = "trace", skip_all)]
    pub(crate) async fn fetch(
        &self,
        project: &Project<Locked>,
        resolver: &dyn ImageResolver,
        arch: &str,
    ) -> Result<()> {
        let target_dir = project.external_kits_dir();
        create_dir_all(&target_dir).await.context(format!(
            "failed to create external-kits directory at {}",
            target_dir.display()
        ))?;

        info!(
            dependencies = ?self.kit.iter().map(ToString::to_string).collect::<Vec<_>>(),
            "Extracting kit dependencies."
        );

        let kit_stream = stream::iter(self.kit.iter());
        kit_stream
            .map(|kit| {
                Result::<_, anyhow::Error>::Ok(async {
                    let image = project.as_project_image(kit)?;
                    DependencyResolver::from_image(&image)?
                        .extract(resolver, &project.external_kits_dir(), arch)
                        .await?;
                    Ok(())
                })
            })
            .try_buffer_unordered(CONCURRENT_KIT_EXTRACTIONS)
            .try_collect::<Vec<_>>()
            .await?;

        self.synchronize_metadata(project).await?;

        info!("Finished fetching kit dependencies.");

        Ok(())
    }

    pub(crate) async fn synchronize_metadata(&self, project: &Project<Locked>) -> Result<()> {
        let mut kit_list = Vec::new();
        let mut ser =
            serde_json::Serializer::with_formatter(&mut kit_list, CanonicalJsonFormatter::new());
        self.external_kit_metadata()
            .serialize(&mut ser)
            .context("failed to serialize external kit metadata")?;
        // Compare the output of the serialize if the file exists
        let external_metadata_file = project.external_kits_metadata();
        if external_metadata_file.exists() {
            let existing = read(&external_metadata_file).await.context(format!(
                "failed to read external kit metadata: {}",
                external_metadata_file.display()
            ))?;
            // If this is the same as what we generated skip the write
            if existing == kit_list {
                return Ok(());
            }
        }
        write(project.external_kits_metadata(), kit_list.as_slice())
            .await
            .context(format!(
                "failed to write external kit metadata: {}",
                project.external_kits_metadata().display()
            ))?;
        Ok(())
    }

    #[instrument(level = "trace", skip(project))]
    async fn resolve(project: &Project<Unlocked>, resolver: &dyn ImageResolver) -> Result<Self> {
        let mut known: HashMap<(ValidIdentifier, ValidIdentifier), Version> = HashMap::new();
        let mut locked: Vec<LockedImage> = Vec::new();
        let mut remaining = project.direct_kit_deps()?;

        let mut sdk_set = HashSet::new();
        if let Some(sdk) = project.direct_sdk_image_dep() {
            // We don't scan over the sdk images as they are not kit images and there is no kit metadata to fetch
            sdk_set.insert(sdk?.clone());
        }
        while !remaining.is_empty() {
            let working_set: Vec<_> = take(&mut remaining);
            for image in working_set.iter() {
                debug!(%image, "Resolving kit '{}'", image.name());
                if let Some(version) =
                    known.get(&(image.name().clone(), image.vendor_name().clone()))
                {
                    let name = image.name().clone();
                    let left_version = image.version().clone();
                    let vendor = image.vendor_name().clone();
                    ensure!(
                        image.version() == version,
                        "cannot have multiple versions of the same kit ({name}-{left_version}@{vendor} \
                        != {name}-{version}@{vendor}",
                    );
                    debug!(
                        ?image,
                        "Skipping kit '{}' as it has already been resolved",
                        image.name()
                    );
                    continue;
                }
                known.insert(
                    (image.name().clone(), image.vendor_name().clone()),
                    image.version().clone(),
                );
                let image_resolver = DependencyResolver::from_image(image)?;
                let (locked_image, metadata) = image_resolver.resolve(resolver).await?;
                let metadata = metadata.context(format!(
                    "failed to validate kit image with name {} from vendor {}",
                    locked_image.name, locked_image.vendor
                ))?;
                locked.push(locked_image);
                sdk_set.insert(project.as_project_image(&metadata.sdk)?);
                for dep in metadata.kits {
                    remaining.push(project.as_project_image(&dep)?);
                }
            }
        }
        debug!(?sdk_set, "Resolving workspace SDK");
        ensure!(
            sdk_set.len() <= 1,
            "cannot use multiple sdks (found sdk: {})",
            sdk_set
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        );
        let sdk = sdk_set
            .iter()
            .next()
            .context("no sdk was found for use, please specify a sdk in Twoliter.toml")?;

        debug!(?sdk, "Resolving workspace SDK");
        let (sdk, _metadata) = DependencyResolver::from_image(sdk)?
            .skip_metadata_retrieval() // SDKs don't have metadata
            .resolve(resolver)
            .await?;

        Ok(Self {
            schema_version: SchemaVersion::<SUPPORTED_TWOLITER_LOCK_SCHEMA_VERSION>,
            kit: locked,
            sdk,
            project_vendor: project.project_vendor.clone(),
        })
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::test_data::projects_dir;
    use async_trait::async_trait;
    use base64::Engine;
    use std::path::Path;

    const MANIFEST_LIST: &str = r#"{"schemaVersion": 2, "mediaType": "application/vnd.oci.image.index.v1+json",
        "manifests": [{"digest": "sha256:aaaa", "size": 1, "platform": {"architecture": "amd64", "os": "linux"}}]}"#;

    /// Serves one manifest list for every image, and kit metadata naming `sdk` for every config.
    #[derive(Debug, Default)]
    struct FakeResolver {
        requested: std::sync::Mutex<Vec<String>>,
    }

    #[async_trait]
    impl ImageResolver for FakeResolver {
        async fn get_manifest(&self, uri: &str) -> Result<Vec<u8>> {
            self.requested.lock().unwrap().push(uri.to_string());
            Ok(MANIFEST_LIST.as_bytes().to_vec())
        }

        async fn get_config_labels(&self, _uri: &str) -> Result<HashMap<String, String>> {
            let metadata = serde_json::json!({
                "name": "core-kit",
                "version": "1.0.0",
                "sdk": {"name": "bottlerocket-sdk", "version": "0.66.0", "vendor": "bottlerocket"},
                "kit": [],
            });
            let encoded = base64::engine::general_purpose::STANDARD
                .encode(serde_json::to_vec(&metadata).unwrap());
            Ok(HashMap::from([(
                image::supported_kit_metadata_label(),
                encoded,
            )]))
        }

        async fn pull_oci_image(&self, _path: &Path, _uri: &str) -> Result<()> {
            unimplemented!()
        }
    }

    fn copy_project(name: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for entry in std::fs::read_dir(projects_dir().join(name)).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_file() {
                std::fs::copy(entry.path(), dir.path().join(entry.file_name())).unwrap();
            }
        }
        dir
    }

    /// `create_lock` writes a lock that [`LockFile::read`] reads back: sources keep the original
    /// registry, digests come from the overridden one.
    #[tokio::test]
    async fn lock_file_reads_created_lock() {
        let dir = copy_project("external-kit");
        std::fs::write(
            dir.path().join("Twoliter.override"),
            "[custom-vendor.core-kit]\nregistry = \"localhost:5000\"\nname = \"core-kit-mirror\"\n",
        )
        .unwrap();
        let resolver = FakeResolver::default();
        let project = Project::load(dir.path().join("Twoliter.toml"))
            .await
            .unwrap();
        project.create_lock(&resolver).await.unwrap();

        let lock = LockFile::read(dir.path().join(TWOLITER_LOCK)).unwrap();
        let digest = crate::manifest_digest(MANIFEST_LIST.as_bytes()).unwrap();
        assert_eq!(
            lock.kits,
            vec![LockedImageView {
                name: "core-kit".into(),
                vendor: "custom-vendor".into(),
                version: Version::new(1, 0, 0),
                source: "definitely-wont-resolve/core-kit:v1.0.0".into(),
                digest: digest.clone(),
            }]
        );
        assert_eq!(
            lock.sdk.source,
            "public.ecr.aws/bottlerocket/bottlerocket-sdk:v0.66.0"
        );
        assert_eq!(lock.sdk.digest, digest);
        assert_eq!(lock.project_vendor, "Bottlerocket");
        let requested = resolver.requested.lock().unwrap();
        assert!(
            requested.contains(&"localhost:5000/core-kit-mirror:v1.0.0".to_string()),
            "{requested:?}"
        );
    }

    #[test]
    fn lock_file_rejects_mismatched_source() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(TWOLITER_LOCK);
        std::fs::write(
            &path,
            "schema-version = 2\nproject-vendor = \"v\"\nkit = []\n\n[sdk]\nname = \"sdk\"\n\
             version = \"1.0.0\"\nvendor = \"v\"\nsource = \"r/sdk:v2.0.0\"\ndigest = \"d\"\n",
        )
        .unwrap();
        let err = format!("{:#}", LockFile::read(&path).unwrap_err());
        assert!(err.contains("Version-source mismatch"), "{err}");
    }
}
