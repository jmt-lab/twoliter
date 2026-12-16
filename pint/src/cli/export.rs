//! `--legacy-layout` and `pint export` (D7, docs/pint/06 "Legacy output layout"): copies what
//! a build produced from edo storage into twoliter's `build/` layout, so twoliter's publishing
//! tasks can consume pint-built artifacts.
//!
//! The directories come from twoliter's `Makefile.toml` and the paths under them from
//! `buildsys::layout` and `twoliter_project::external_kit_dir`.

use super::{BuildTarget, EdoSnafu, Error};
use crate::load::legacy::makefile;
use crate::lower::{
    kit_addr, kit_pin_element, package_addr, package_instance_addr, variant_addr,
    variant_kmodkit_addr, variant_migrations_addr, variant_repack_addr,
};
use crate::model::{KitName, PackageName, ProjectModel};
use buildsys::manifest::SupportedArch;
use edo::context::{Addr, Context};
use edo::storage::Id;
use edo::util::Reader;
use snafu::ResultExt;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// The `Makefile.toml` variables of the build directories pint exports into.
pub const PACKAGES_DIR: &str = "BUILDSYS_PACKAGES_DIR";
pub const KITS_DIR: &str = "BUILDSYS_KITS_DIR";
pub const IMAGES_DIR: &str = "BUILDSYS_IMAGES_DIR";
pub const EXTERNAL_KITS_DIR: &str = "BUILDSYS_EXTERNAL_KITS_DIR";
/// The `Makefile.toml` variable of the directory the others are in.
pub const BUILD_DIR: &str = "BUILDSYS_BUILD_DIR";

/// The name of the link to the newest images of a variant, as `Makefile.toml`'s `build-variant`
/// task names it.
pub const LATEST: &str = "latest";

/// twoliter's output directories for a project root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyLayout {
    pub packages: PathBuf,
    pub kits: PathBuf,
    pub images: PathBuf,
    pub external_kits: PathBuf,
}

impl LegacyLayout {
    /// The directories `Makefile.toml` defines for the project at `root`.
    pub fn new(root: &Path) -> Self {
        let dir = |var: &str| {
            PathBuf::from(
                makefile::env(var, root)
                    .unwrap_or_else(|| panic!("Makefile.toml defines {var} statically")),
            )
        };
        Self {
            packages: dir(PACKAGES_DIR),
            kits: dir(KITS_DIR),
            images: dir(IMAGES_DIR),
            external_kits: dir(EXTERNAL_KITS_DIR),
        }
    }

    /// The layout [`new`](Self::new) names for `root`, moved from `root`'s build directory
    /// into `dir`, to materialize artifacts outside the project.
    pub fn under(root: &Path, dir: &Path) -> Self {
        let layout = Self::new(root);
        let build = PathBuf::from(
            makefile::env(BUILD_DIR, root)
                .unwrap_or_else(|| panic!("Makefile.toml defines {BUILD_DIR} statically")),
        );
        let rebase = |path: PathBuf| {
            dir.join(
                path.strip_prefix(&build)
                    .expect("Makefile.toml's build directories are under BUILDSYS_BUILD_DIR"),
            )
        };
        Self {
            packages: rebase(layout.packages),
            kits: rebase(layout.kits),
            images: rebase(layout.images),
            external_kits: rebase(layout.external_kits),
        }
    }

    pub fn package_dir(&self, package: &str) -> PathBuf {
        buildsys::layout::package_dir(&self.packages, package)
    }

    pub fn kit_dir(&self, kit: &str, arch: &str) -> PathBuf {
        buildsys::layout::kit_dir(&self.kits, kit).join(arch)
    }

    pub fn variant_dir(&self, arch: &str, variant: &str, version_full: &str) -> PathBuf {
        buildsys::layout::variant_image_dir(&self.images, arch, variant, version_full)
    }

    pub fn external_kit_dir(&self, vendor: &str, name: &str, arch: &str) -> PathBuf {
        twoliter_project::external_kit_dir(&self.external_kits, vendor, name, arch)
    }
}

/// What exporting a target copies: the target and everything its build produced.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Exports {
    pub packages: BTreeSet<PackageName>,
    pub kits: BTreeSet<KitName>,
    pub variant: Option<String>,
    /// The variant's repacked images, which replace its images.
    pub repack: Option<String>,
}

/// The packages and local kits a build of `target` produces, as twoliter's `build-package`,
/// `build-kit`, and `build-variant` tasks leave them under `build/`.
pub fn exports(model: &ProjectModel, target: &BuildTarget) -> Exports {
    let mut out = Exports::default();
    let mut kits = BTreeSet::new();
    match target {
        BuildTarget::Package(t) => {
            out.packages = model.package_closure([&t.name]);
        }
        BuildTarget::Kit(t) => {
            kits = model.kit_closure([&t.name]);
        }
        BuildTarget::Variant(t) => {
            if let Some(variant) = model.variants.get(&t.name) {
                out.packages = model.package_closure(&variant.local_packages);
                kits = model.kit_closure(&variant.kits);
            }
            out.variant = Some(t.name.clone());
        }
        // `repack-variant` only writes the images.
        BuildTarget::Repack(r) => {
            out.repack = Some(r.target.name.clone());
            return out;
        }
    }
    // A kit's packages need kits of their own, whose packages need more: build both sets up
    // until neither grows.
    loop {
        let before = (out.packages.len(), kits.len());
        for kit in &kits {
            if let Some(kit) = model.kits.get(kit) {
                out.packages.extend(model.package_closure(&kit.packages));
            }
        }
        for pkg in out.packages.clone() {
            if let Some(pkg) = model.packages.get(&pkg) {
                kits.extend(model.package_kits(pkg));
            }
        }
        if (out.packages.len(), kits.len()) == before {
            break;
        }
    }
    out.kits = kits;
    out
}

/// The build of each exported package: for a variant, the keyed instance it installs of a
/// variant-sensitive package; otherwise the shared build.
pub fn package_addrs(
    model: &ProjectModel,
    exports: &Exports,
) -> crate::lower::Result<BTreeMap<PackageName, String>> {
    let variant = exports
        .variant
        .as_ref()
        .and_then(|name| model.variants.get(name));
    let installed = variant
        .map(|v| model.package_closure(&v.local_packages))
        .unwrap_or_default();
    exports
        .packages
        .iter()
        .map(|name| {
            let at = match variant {
                Some(variant) if installed.contains(name) => {
                    package_instance_addr(model, name, variant)?
                }
                _ => package_addr(name, None),
            };
            Ok((name.clone(), at))
        })
        .collect()
}

fn io(path: &Path) -> impl FnOnce(std::io::Error) -> Error + '_ {
    move |source| Error::Export {
        path: path.to_path_buf(),
        message: source.to_string(),
    }
}

/// Unpacks the stored artifact `id` into `dest`.
async fn unpack(ctx: &Context, id: &Id, what: &str, dest: &Path) -> crate::Result<()> {
    let storage = ctx.storage();
    let missing = |e: edo::storage::StorageError| Error::Export {
        path: dest.to_path_buf(),
        message: format!("{what} is not built ({e}); run `pint build` first"),
    };
    let artifact = storage.safe_open(id).await.map_err(missing)?;
    tokio::fs::create_dir_all(dest).await.map_err(io(dest))?;
    for layer in artifact.layers() {
        let unsupported = |message: String| Error::Export {
            path: dest.to_path_buf(),
            message: format!("{what}: {message}"),
        };
        if artifact.config().path_hint_for(layer.digest()).is_some() {
            return Err(unsupported("layers with path hints are not supported".into()).into());
        }
        if !layer.media_type().is_archive() {
            return Err(unsupported(format!("unsupported layer {}", layer.media_type())).into());
        }
        let mut reader = storage
            .safe_read(layer)
            .await
            .map_err(|e| unsupported(e.to_string()))?;
        if layer.media_type().is_compressed() {
            reader = Reader::with_decompression(reader, &layer.media_type().compression());
        }
        edo::util::archive::unpack(reader, dest, true)
            .await
            .map_err(io(dest))?;
    }
    Ok(())
}

/// Removes `dir`, so an export replaces what an earlier build left, as buildsys cleans its
/// outputs before a build.
async fn clear(dir: &Path) -> crate::Result<()> {
    match tokio::fs::remove_dir_all(dir).await {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(io(dir)(e).into()),
        _ => Ok(()),
    }
}

/// The name `rpm2kit` gives a kit's OCI archive.
pub fn kit_archive_name(kit: &str, version: &str, build_id: &str, arch: &str) -> String {
    format!("{kit}-v{version}-{build_id}-{arch}.tar")
}

/// `seconds` since the epoch as `%Y-%m-%dT%H:%M:%SZ`, as `rpm2kit` dates the kit image.
fn utc_timestamp(seconds: i64) -> String {
    let (days, secs) = (seconds.div_euclid(86_400), seconds.rem_euclid(86_400));
    // Howard Hinnant's civil-from-days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        secs / 3600,
        secs % 3600 / 60,
        secs % 60
    )
}

fn sha256_hex(body: &[u8]) -> String {
    use sha2_0_11::{Digest, Sha256};
    hex::encode(Sha256::digest(body))
}

/// The kit image `rpm2kit` writes next to the kit's repository: an OCI image layout with the
/// kit's repository layers and its metadata label, for `twoliter publish-kit`.
struct KitArchive {
    /// `(sha256 hex, body)` of every blob.
    blobs: Vec<(String, Vec<u8>)>,
    index: String,
}

impl KitArchive {
    /// The archive of the stored kit image `id`, built for `arch` at `timestamp` (seconds).
    async fn new(
        ctx: &Context,
        id: &Id,
        arch: SupportedArch,
        timestamp: i64,
        what: &str,
        dest: &Path,
    ) -> crate::Result<Self> {
        let storage = ctx.storage();
        let fail = |message: String| Error::Export {
            path: dest.to_path_buf(),
            message: format!("{what}: {message}"),
        };
        let artifact = storage
            .safe_open(id)
            .await
            .map_err(|e| fail(format!("is not built ({e}); run `pint build` first")))?;
        let mut bodies = Vec::new();
        for layer in artifact.layers() {
            let mut reader = storage
                .safe_read(layer)
                .await
                .map_err(|e| fail(e.to_string()))?;
            if layer.media_type().is_compressed() {
                reader = Reader::with_decompression(reader, &layer.media_type().compression());
            }
            let mut body = Vec::new();
            tokio::io::AsyncReadExt::read_to_end(&mut reader, &mut body)
                .await
                .map_err(|e| fail(e.to_string()))?;
            bodies.push(body);
        }
        Ok(Self::from_layers(
            bodies,
            artifact.config().metadata().clone(),
            arch,
            timestamp,
        ))
    }

    /// The archive of a kit image with the uncompressed `layers` and `metadata`. The kit
    /// transform stores the layers in `rpm2kit`'s order (bash's associative-array order), so
    /// they are kept as they are.
    fn from_layers(
        layers: Vec<Vec<u8>>,
        mut metadata: serde_json::Value,
        arch: SupportedArch,
        timestamp: i64,
    ) -> Self {
        let mut blobs = Vec::new();
        let (mut descriptors, mut diff_ids) = (Vec::new(), Vec::new());
        for body in layers {
            let digest = sha256_hex(&body);
            descriptors.push(format!(
                r#"{{"mediaType":"application/vnd.oci.image.layer.v1.tar","digest":"sha256:{digest}","size":{}}}"#,
                body.len()
            ));
            diff_ids.push(format!("sha256:{digest}"));
            blobs.push((digest, body));
        }

        // `rpm2kit`'s label: the metadata without the package list, keys sorted, base64 of
        // the compact JSON with a trailing newline.
        if let Some(map) = metadata.as_object_mut() {
            map.remove("packages");
        }
        let json = |value: &serde_json::Value| value.to_string();
        let label = {
            use base64::Engine;
            base64::engine::general_purpose::STANDARD.encode(format!("{}\n", json(&metadata)))
        };
        let oci_arch = crate::transform::oci_arch(arch);
        let created = utc_timestamp(timestamp);
        // The same documents, in the same key order, as `rpm2kit`'s `jq --compact-output`.
        let config = format!(
            r#"{{"architecture":"{oci_arch}","config":{{"Env":[],"WorkingDir":"/","OnBuild":null,"Labels":{{"{}":"{label}"}}}},"created":"{created}","history":[],"os":"linux","rootfs":{{"type":"layers","diff_ids":{}}}}}"#,
            crate::source::kit_image::KIT_METADATA_LABEL,
            json(&serde_json::json!(diff_ids)),
        ) + "\n";
        let config_digest = sha256_hex(config.as_bytes());
        let manifest = format!(
            r#"{{"schemaVersion":2,"mediaType":"application/vnd.oci.image.manifest.v1+json","config":{{"mediaType":"application/vnd.oci.image.config.v1+json","digest":"sha256:{config_digest}","size":{}}},"layers":[{}]}}"#,
            config.len(),
            descriptors.join(","),
        ) + "\n";
        let manifest_digest = sha256_hex(manifest.as_bytes());
        let index = format!(
            r#"{{"schemaVersion":2,"manifests":[{{"mediaType":"application/vnd.oci.image.manifest.v1+json","digest":"sha256:{manifest_digest}","size":{},"annotations":{{"org.opencontainers.image.created":"{created}"}},"platform":{{"architecture":"{oci_arch}","os":"linux"}}}}]}}"#,
            manifest.len(),
        ) + "\n";
        blobs.push((config_digest, config.into_bytes()));
        blobs.push((manifest_digest, manifest.into_bytes()));
        Self { blobs, index }
    }

    /// Writes the archive to `path`, replacing it whole.
    fn write(&self, path: &Path, mtime: u64) -> crate::Result<()> {
        let parent = path.parent().unwrap_or(Path::new("."));
        let mut tmp = tempfile::NamedTempFile::new_in(parent).map_err(io(parent))?;
        let written = (|| -> std::io::Result<()> {
            let mut builder = tar::Builder::new(tmp.as_file_mut());
            let mut append = |name: &str, body: &[u8], dir: bool| {
                let mut header = tar::Header::new_ustar();
                header.set_entry_type(if dir {
                    tar::EntryType::Directory
                } else {
                    tar::EntryType::Regular
                });
                header.set_mode(if dir { 0o755 } else { 0o644 });
                header.set_mtime(mtime);
                header.set_size(body.len() as u64);
                builder.append_data(&mut header, name, body)
            };
            append(
                "oci-layout",
                b"{\"imageLayoutVersion\": \"1.0.0\"}\n",
                false,
            )?;
            append("index.json", self.index.as_bytes(), false)?;
            append("blobs/", b"", true)?;
            append("blobs/sha256/", b"", true)?;
            for (digest, body) in &self.blobs {
                append(&format!("blobs/sha256/{digest}"), body, false)?;
            }
            builder.finish()
        })();
        written.map_err(io(path))?;
        tmp.persist(path).map_err(|e| io(path)(e.error))?;
        Ok(())
    }
}

async fn transform_id(ctx: &Context, at: &str) -> crate::Result<Id> {
    let addr = super::parse_addr(at)?;
    let transform = ctx.get_transform(&addr).ok_or_else(|| Error::Export {
        path: PathBuf::new(),
        message: format!("{at} is not part of the project"),
    })?;
    Ok(transform
        .get_unique_id(&ctx.get_handle())
        .await
        .map_err(|e| Error::Export {
            path: PathBuf::new(),
            message: format!("{at}: {e}"),
        })?)
}

/// Unpacks the stored artifact of `at` into `dest`.
pub(super) async fn unpack_stored(ctx: &Context, at: &str, dest: &Path) -> crate::Result<()> {
    let what = format!("the output of {at}");
    let id = stored(ctx, at, &what).await?;
    unpack(ctx, &id, &what, dest).await
}

/// Whether the artifact of `at` is in storage.
pub async fn is_built(ctx: &Context, at: &str) -> crate::Result<bool> {
    let id = transform_id(ctx, at).await?;
    Ok(ctx.storage().safe_open(&id).await.is_ok())
}

/// The id of the artifact of `at`, `what`, which must be in storage.
async fn stored(ctx: &Context, at: &str, what: &str) -> crate::Result<Id> {
    let id = transform_id(ctx, at).await?;
    ctx.storage()
        .safe_open(&id)
        .await
        .map_err(|e| Error::Export {
            path: PathBuf::new(),
            message: format!("{what} is not built ({e}); run `pint build` first"),
        })?;
    Ok(id)
}

/// The stored images, migrations, and kmod kit of variant `name`, with what each one is.
async fn variant_artifacts(ctx: &Context, name: &str) -> crate::Result<Vec<(Id, String)>> {
    let mut artifacts = Vec::new();
    for (at, what) in [
        (variant_addr(name), "images"),
        (variant_migrations_addr(name), "migrations"),
        (variant_kmodkit_addr(name), "kmod kit"),
    ] {
        let what = format!("the {what} of variant `{name}`");
        artifacts.push((stored(ctx, &at, &what).await?, what));
    }
    Ok(artifacts)
}

/// Writes the `artifacts` of variant `name` into its directory of `layout`, replacing an
/// earlier export of the same version, and points `latest` at it. Returns the directory.
async fn write_variant(
    ctx: &Context,
    model: &ProjectModel,
    layout: &LegacyLayout,
    name: &str,
    artifacts: &[(Id, String)],
) -> crate::Result<PathBuf> {
    let arch = target_arch(ctx)?.to_string();
    let (build_id, _) = crate::transform::build_id(ctx.args());
    let version_full = format!("{}-{build_id}", model.release_version);
    let dest = layout.variant_dir(&arch, name, &version_full);
    clear(&dest).await?;
    // Each artifact holds `<version-full>/`, as the scripts write their output; twoliter's
    // `variant` stage merges the images, migrations, and kmod kit into it.
    let parent = dest.parent().unwrap_or(&dest).to_path_buf();
    for (id, what) in artifacts {
        unpack(ctx, id, what, &parent).await?;
    }
    link_latest(&dest, &version_full).await?;
    Ok(dest)
}

/// Copies the images, migrations, and kmod kit of the built variant `name` into `layout`, as
/// `export` does for a variant but without its packages and kits. Returns the variant's
/// directory, `BUILDSYS_VARIANT_DIR`.
pub async fn export_variant(
    ctx: &Context,
    model: &ProjectModel,
    name: &str,
    layout: &LegacyLayout,
) -> crate::Result<PathBuf> {
    let artifacts = variant_artifacts(ctx, name).await?;
    write_variant(ctx, model, layout, name, &artifacts).await
}

/// Copies the built local kit `name` into `layout`: its repository and the OCI archive of its
/// image, as `export` does. Returns the kit's directory under `layout.kits`.
pub async fn export_kit(
    ctx: &Context,
    model: &ProjectModel,
    name: &KitName,
    layout: &LegacyLayout,
) -> crate::Result<PathBuf> {
    let kit = model.kits.get(name).ok_or_else(|| Error::Unknown {
        what: "local kit".to_string(),
        name: name.to_string(),
    })?;
    let what = format!("kit `{name}`");
    let id = stored(ctx, &kit_addr(&kit.vendor, &kit.name), &what).await?;
    write_kit(ctx, model, layout, &kit.name, &id, &what).await?;
    Ok(buildsys::layout::kit_dir(&layout.kits, &kit.name))
}

/// Writes the stored kit `id` and its OCI archive into `layout`.
async fn write_kit(
    ctx: &Context,
    model: &ProjectModel,
    layout: &LegacyLayout,
    kit: &str,
    id: &Id,
    what: &str,
) -> crate::Result<()> {
    let target_arch = target_arch(ctx)?;
    let arch = target_arch.to_string();
    let (build_id, timestamp) = crate::transform::build_id(ctx.args());
    let dest = layout.kit_dir(kit, &arch);
    clear(&dest).await?;
    unpack(ctx, id, what, &dest).await?;
    export_kit_archive(
        ctx,
        model,
        id,
        (target_arch, &arch),
        (&build_id, &timestamp),
        what,
        &dest,
    )
    .await
}

fn target_arch(ctx: &Context) -> crate::Result<SupportedArch> {
    Ok(
        crate::transform::target_arch(ctx.args()).map_err(|e| Error::Arch {
            message: e.to_string(),
        })?,
    )
}

/// Copies the artifacts of `target` from storage into `layout`, normally `model`'s legacy
/// layout. The build id comes from the context's arguments, as it did for the build.
///
/// Every artifact is resolved and found in storage before anything is cleared, so an export
/// that cannot run leaves what an earlier one wrote.
pub async fn export(
    ctx: &Context,
    model: &ProjectModel,
    target: &BuildTarget,
    layout: &LegacyLayout,
) -> crate::Result<()> {
    let arch = target_arch(ctx)?.to_string();
    let (build_id, _) = crate::transform::build_id(ctx.args());
    let exports = exports(model, target);

    let package_addrs = package_addrs(model, &exports).map_err(|e| Error::Export {
        path: PathBuf::new(),
        message: e.to_string(),
    })?;
    let mut packages = Vec::new();
    for (name, at) in &package_addrs {
        let what = format!("package `{name}`");
        packages.push((name, stored(ctx, at, &what).await?, what));
    }
    let mut kits = Vec::new();
    for name in &exports.kits {
        let kit = &model.kits[name];
        let what = format!("kit `{name}`");
        let id = stored(ctx, &kit_addr(&kit.vendor, &kit.name), &what).await?;
        kits.push((kit, id, what));
    }
    let mut variant = None;
    if let Some(name) = &exports.variant {
        variant = Some((name, variant_artifacts(ctx, name).await?));
    }
    let mut repack = None;
    if let Some(name) = &exports.repack {
        let what = format!("the repacked images of `{name}`");
        repack = Some((
            name,
            stored(ctx, &variant_repack_addr(name), &what).await?,
            what,
        ));
    }

    for (name, id, what) in &packages {
        clear(&layout.package_dir(name)).await?;
        // The artifact holds `<package>/*.rpm`.
        unpack(ctx, id, what, &layout.packages).await?;
    }
    for (kit, id, what) in &kits {
        write_kit(ctx, model, layout, &kit.name, id, what).await?;
    }
    if let Some((name, artifacts)) = &variant {
        write_variant(ctx, model, layout, name, artifacts).await?;
    }
    if let Some((name, id, what)) = &repack {
        let version_full = format!("{}-{build_id}", model.release_version);
        let dest = layout.variant_dir(&arch, name, &version_full);
        let parent = dest.parent().unwrap_or(&dest).to_path_buf();
        replace_dir(ctx, id, what, &parent).await?;
        link_latest(&dest, &version_full).await?;
        return Ok(());
    }
    export_external_kits(ctx, model, layout, &arch).await
}

/// Replaces `dir` with the artifact `id`, as `imgrepack` empties the variant's directory before
/// it writes the repacked images. The artifact is unpacked next to `dir` first, so an unpack
/// that fails leaves `dir` as it was.
async fn replace_dir(ctx: &Context, id: &Id, what: &str, dir: &Path) -> crate::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let above = dir.parent().unwrap_or(Path::new("."));
    tokio::fs::create_dir_all(above).await.map_err(io(above))?;
    let staged = tempfile::Builder::new()
        .prefix(".pint-export-")
        .tempdir_in(above)
        .map_err(io(above))?;
    unpack(ctx, id, what, staged.path()).await?;
    // As `create_dir_all` would have made it, not the temporary directory's 0700.
    tokio::fs::set_permissions(staged.path(), std::fs::Permissions::from_mode(0o755))
        .await
        .map_err(io(staged.path()))?;
    clear(dir).await?;
    tokio::fs::rename(staged.path(), dir)
        .await
        .map_err(io(dir))?;
    Ok(())
}

/// Points `latest` next to `dest` at it, as `build-variant` does.
async fn link_latest(dest: &Path, version_full: &str) -> crate::Result<()> {
    let latest = dest.with_file_name(LATEST);
    match tokio::fs::remove_file(&latest).await {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(io(&latest)(e).into()),
        _ => {}
    }
    tokio::fs::symlink(version_full, &latest)
        .await
        .map_err(io(&latest))?;
    Ok(())
}

/// Writes the OCI archive of the kit image `id` next to its repository `repo`, replacing the
/// archives of earlier builds of the kit for this arch.
async fn export_kit_archive(
    ctx: &Context,
    model: &ProjectModel,
    id: &Id,
    (target_arch, arch): (SupportedArch, &str),
    (build_id, timestamp): (&str, &str),
    what: &str,
    repo: &Path,
) -> crate::Result<()> {
    let dir = repo
        .parent()
        .expect("a kit's repository is under its kit directory");
    let name = dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let seconds: i64 = timestamp.parse().map_err(|_| Error::Export {
        path: dir.to_path_buf(),
        message: format!("{what}: build timestamp `{timestamp}` is not a number"),
    })?;
    let mut old = tokio::fs::read_dir(dir).await.map_err(io(dir))?;
    let suffix = format!("-{arch}.tar");
    while let Some(entry) = old.next_entry().await.map_err(io(dir))? {
        let file = entry.file_name().to_string_lossy().into_owned();
        if file.starts_with(&format!("{name}-v")) && file.ends_with(&suffix) {
            tokio::fs::remove_file(entry.path())
                .await
                .map_err(io(&entry.path()))?;
        }
    }
    let archive = KitArchive::new(ctx, id, target_arch, seconds, what, dir).await?;
    let path = dir.join(kit_archive_name(
        &name,
        &model.release_version,
        build_id,
        arch,
    ));
    archive.write(&path, seconds.max(0) as u64)
}

/// Copies every external kit the build pulled into `build/external-kits/`.
async fn export_external_kits(
    ctx: &Context,
    model: &ProjectModel,
    layout: &LegacyLayout,
    arch: &str,
) -> crate::Result<()> {
    let lock = ctx.resolved_lock();
    let platform = crate::source::kit_image::twoliter_arch_to_oci_platform(arch);
    for kit in &model.external_kits {
        let at = kit_addr(&kit.vendor, &kit.name);
        let addr = Addr::parse(&at).map_err(Box::new).context(EdoSnafu)?;
        // A kit-override pin takes the place of the kit's requirement, so it is not in the lock.
        let pinned = kit_pin_element(model, &kit.vendor, &kit.name).map_err(|e| Error::Export {
            path: PathBuf::new(),
            message: format!("{at}: {e}"),
        })?;
        let Some(mut element) =
            pinned.or_else(|| lock.as_ref().and_then(|l| l.content().get(&addr).cloned()))
        else {
            continue;
        };
        element.config.insert(
            "platform".to_string(),
            serde_json::to_value(&platform).map_err(|e| Error::Serialize {
                message: e.to_string(),
            })?,
        );
        let source = ctx
            .add_source(&element)
            .await
            .map_err(Box::new)
            .context(EdoSnafu)?;
        let id = source
            .cached_unique_id(&ctx.get_handle())
            .await
            .map_err(|e| Error::Export {
                path: PathBuf::new(),
                message: format!("{at}: {e}"),
            })?;
        if !ctx.storage().has_local(&id).await.unwrap_or(false) {
            continue;
        }
        let dest = layout.external_kit_dir(&kit.vendor, &kit.name, arch);
        unpack(ctx, &id, &format!("external kit {at}"), &dest).await?;
    }
    Ok(())
}

#[cfg(test)]
mod test {
    use super::*;

    /// The layout matches the directories `Makefile.toml` passes buildsys and twoliter's own
    /// external kit directory.
    #[test]
    fn layout_matches_twoliter() {
        let root = Path::new("/work/project");
        let layout = LegacyLayout::new(root);
        assert_eq!(layout.packages, root.join("build/rpms"));
        assert_eq!(layout.kits, root.join("build/kits"));
        assert_eq!(layout.images, root.join("build/images"));
        assert_eq!(
            layout.external_kits,
            root.join(buildsys_config::EXTERNAL_KIT_DIRECTORY)
        );
        assert_eq!(layout.package_dir("pkg-a"), root.join("build/rpms/pkg-a"));
        assert_eq!(
            layout.kit_dir("core-kit", "x86_64"),
            root.join("build/kits/core-kit/x86_64")
        );
        assert_eq!(
            layout.variant_dir("x86_64", "aws-dev", "1.0.0-abcd1234"),
            root.join("build/images/x86_64-aws-dev/1.0.0-abcd1234")
        );
        assert_eq!(
            layout.external_kit_dir("bottlerocket", "core-kit", "aarch64"),
            root.join("build/external-kits/bottlerocket/core-kit/aarch64")
        );
        // `build-variant` links `latest` next to the versioned directory.
        let makefile = build_scripts::MAKEFILE_TOML.body;
        assert!(makefile.contains(&format!(
            "ln -snf \"${{BUILDSYS_VERSION_FULL}}\" \"${{BUILDSYS_OUTPUT_DIR}}/{LATEST}\""
        )));
        assert!(makefile.contains(
            "BUILDSYS_OUTPUT_DIR = \"${BUILDSYS_IMAGES_DIR}/${BUILDSYS_ARCH}-${BUILDSYS_VARIANT}\""
        ));
        assert!(makefile.contains(
            "BUILDSYS_VERSION_FULL=\"${BUILDSYS_VERSION_IMAGE}-${BUILDSYS_VERSION_BUILD}\""
        ));
    }

    #[test]
    fn exports_follow_the_build() {
        let (_dir, root) = crate::test_util::project_copy("local-kit");
        let model = crate::load::load(&root, &Default::default()).unwrap().model;
        let target = |name: &str| super::super::Target {
            name: name.into(),
            args: Vec::new(),
        };
        let kit = exports(&model, &BuildTarget::Kit(target("extra-3-kit")));
        assert_eq!(
            kit.kits,
            ["core-kit", "extra-1-kit", "extra-2-kit", "extra-3-kit"]
                .map(String::from)
                .into()
        );
        assert!(kit.packages.contains("pkg-f"), "{kit:?}");
        let pkg = exports(&model, &BuildTarget::Package(target("pkg-g")));
        // pkg-g builds against core-kit, whose packages are built with it.
        assert!(pkg.kits.contains("core-kit"));
        assert_eq!(
            pkg.packages,
            ["pkg-a-1.27", "pkg-f", "pkg-g"].map(String::from).into()
        );
        let variant = exports(&model, &BuildTarget::Variant(target("hello-ootb")));
        assert_eq!(variant.variant.as_deref(), Some("hello-ootb"));
        assert!(variant.kits.contains("extra-3-kit"));
    }

    /// A variant's variant-sensitive packages are exported from the build it installs.
    #[test]
    fn variant_exports_keyed_packages() {
        use crate::model::validate::test::{model, package};
        let mut m = model();
        let mut sensitive = package("s", &[]);
        sensitive.variant_sensitive = Some(buildsys::manifest::VariantSensitivity::Specific(
            buildsys::manifest::SensitivityType::Platform,
        ));
        m.packages.insert("s".into(), sensitive);
        m.packages.insert("a".into(), package("a", &["s"]));
        m.variants.insert(
            "aws-dev".into(),
            crate::model::Variant {
                name: "aws-dev".into(),
                dir: "variants/aws-dev".into(),
                manifest: Default::default(),
                local_packages: ["a".to_string()].into(),
                kits: Default::default(),
            },
        );
        let target = |name: &str| super::super::Target {
            name: name.into(),
            args: Vec::new(),
        };
        let variant = exports(&m, &BuildTarget::Variant(target("aws-dev")));
        assert_eq!(
            package_addrs(&m, &variant).unwrap(),
            BTreeMap::from([
                ("a".to_string(), "//packages/a".to_string()),
                ("s".to_string(), "//packages/s@aws".to_string()),
            ])
        );
        let pkg = exports(&m, &BuildTarget::Package(target("a")));
        assert_eq!(
            package_addrs(&m, &pkg).unwrap()["s"],
            "//packages/s".to_string()
        );
    }

    /// An export whose artifacts are not all built fails before it clears anything.
    #[tokio::test]
    async fn unbuilt_exports_keep_earlier_outputs() {
        use clap::Parser;
        let (dir, root) = crate::test_util::project_copy("local-kit");
        let storage = dir.path().join("storage");
        let args = super::super::Args::try_parse_from([
            "pint".as_ref(),
            "--project".as_ref(),
            root.as_os_str(),
            "--storage".as_ref(),
            storage.as_os_str(),
            "--event-log".as_ref(),
            "none".as_ref(),
            "update".as_ref(),
        ] as [&std::ffi::OsStr; 8])
        .unwrap();
        let (ctx, model) = super::super::context::create_context(
            &args,
            "<test>",
            Vec::new(),
            edo::context::LockMode::Locked,
        )
        .await
        .unwrap();
        let arch = crate::transform::target_arch(ctx.args())
            .unwrap()
            .to_string();
        let (build_id, _) = crate::transform::build_id(ctx.args());
        let layout = LegacyLayout::new(&model.root);
        let target = BuildTarget::Variant(super::super::Target {
            name: "hello-ootb".into(),
            args: Vec::new(),
        });
        let packages = package_addrs(&model, &exports(&model, &target)).unwrap();
        let version_full = format!("{}-{build_id}", model.release_version);
        let outputs = [
            layout.variant_dir(&arch, "hello-ootb", &version_full),
            layout.package_dir(packages.keys().next().unwrap()),
        ];
        for dir in &outputs {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(dir.join("old"), "old").unwrap();
        }
        let err = export(&ctx, &model, &target, &layout).await.unwrap_err();
        assert!(err.to_string().contains("run `pint build` first"), "{err}");
        for dir in &outputs {
            assert!(dir.join("old").exists(), "{} was cleared", dir.display());
        }
        // A repack replaces every version of the variant, so it keeps them all until then.
        let earlier = layout.variant_dir(&arch, "hello-ootb", "0.0.1-earlier");
        std::fs::create_dir_all(&earlier).unwrap();
        std::fs::write(earlier.join("old.img"), "old").unwrap();
        let repack = BuildTarget::Repack(super::super::RepackTarget {
            target: super::super::Target {
                name: "hello-ootb".into(),
                args: Vec::new(),
            },
            input_dir: None,
        });
        // It fails resolving the repack, which needs a signing profile the project lacks.
        assert!(export(&ctx, &model, &repack, &layout).await.is_err());
        assert!(earlier.join("old.img").exists());
    }

    #[test]
    fn kit_archives_are_oci_layouts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("k.tar");
        let archive = KitArchive {
            blobs: vec![("ab".into(), b"blob".to_vec())],
            index: "{}\n".into(),
        };
        archive.write(&path, 1_700_000_000).unwrap();
        let mut tar = tar::Archive::new(std::fs::File::open(&path).unwrap());
        let names: Vec<String> = tar
            .entries()
            .unwrap()
            .map(|e| e.unwrap().path().unwrap().display().to_string())
            .collect();
        assert_eq!(
            names,
            [
                "oci-layout",
                "index.json",
                "blobs/",
                "blobs/sha256/",
                "blobs/sha256/ab"
            ]
        );
    }

    /// The kit transform stores the layers in `rpm2kit`'s order; the archive keeps it, even for
    /// digests in one bash hash bucket, whose order a second pass would reverse.
    #[test]
    fn kit_archives_keep_the_stored_layer_order() {
        use crate::transform::kit::bash_assoc_order;
        let layer = |i: u32| format!("layer {i}").into_bytes();
        let same_bucket = |a: &str, b: &str| {
            bash_assoc_order([a, b]) == [b, a] && bash_assoc_order([b, a]) == [a, b]
        };
        let (first, second) = (1..)
            .find_map(|j| {
                let dj = sha256_hex(&layer(j));
                (0..j).find_map(|i| same_bucket(&sha256_hex(&layer(i)), &dj).then_some((i, j)))
            })
            .unwrap();
        // As `rpm2kit` lists them: the later key heads the bucket.
        let stored = vec![layer(second), layer(first)];
        let digests: Vec<String> = stored.iter().map(|l| sha256_hex(l)).collect();
        let archive = KitArchive::from_layers(
            stored,
            serde_json::json!({}),
            SupportedArch::X86_64,
            1_700_000_000,
        );
        let manifest = archive
            .blobs
            .iter()
            .find_map(|(_, body)| {
                let value: serde_json::Value = serde_json::from_slice(body).ok()?;
                value.get("layers").cloned()
            })
            .unwrap();
        let listed: Vec<&str> = manifest
            .as_array()
            .unwrap()
            .iter()
            .map(|l| l["digest"].as_str().unwrap().trim_start_matches("sha256:"))
            .collect();
        assert_eq!(listed, digests);
    }

    #[test]
    fn utc_timestamps_match_date() {
        assert_eq!(utc_timestamp(0), "1970-01-01T00:00:00Z");
        assert_eq!(utc_timestamp(1_700_000_000), "2023-11-14T22:13:20Z");
        assert_eq!(utc_timestamp(951_782_400), "2000-02-29T00:00:00Z");
    }

    #[test]
    fn kit_archive_names_match_rpm2kit() {
        assert_eq!(
            kit_archive_name("core-kit", "1.0.0", "abcd1234", "x86_64"),
            "core-kit-v1.0.0-abcd1234-x86_64.tar"
        );
        let rpm2kit = build_scripts::RPM2KIT.body;
        assert!(
            rpm2kit
                .contains("FILENAME_PREFIX=\"${KIT:?}-v${VERSION_ID:?}-${BUILD_ID:?}-${ARCH:?}\"")
        );
        assert!(rpm2kit.contains("tar -cf \"${OUTPUT_DIR}/${FILENAME_PREFIX}.tar\""));
    }
}
