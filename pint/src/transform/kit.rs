//! The `kit` transform: builds a local kit (`//kits/<vendor>/<kit>`).
//!
//! Runs the `kitbuild` stage of `build.Dockerfile` through `build-kit` (which runs `rpm2kit`)
//! for the repository, then writes the edo kit image: one layer per `Packages/<package>`
//! directory plus one for `repodata`, created the way `rpm2kit` creates its OCI layers, with the
//! kit metadata on the artifact config (docs/pint/08, "Kit note").
//!
//! Workspace layout: `bin/` (scripts), `build/rpms/<p>/` (`--rpms-dir`),
//! `build/external-kits/` (external kits and `external-kit-metadata.json`), and `output/`
//! (`--output-dir`; the repository is `output/<arch>/`).

use super::{
    BIN, Result, ScopedSource, Step, UniqueId, addr, addrs, build_id, cache_sources, config,
    needs_fetch, run_step, stage_external_kits, stage_id, stage_scripts, status, target_arch,
    transform_ids,
};
use crate::lower::wire::KitConfig;
use async_trait::async_trait;
use build_scripts::{BUILD_KIT, OCIHELPER, RPM2KIT, Script};
use buildsys::manifest::SupportedArch;
use edo::context::{Addr, Context, Element, FromElement, Handle, Log};
use edo::environment::Environment;
use edo::storage::{Artifact, Compression, Config, Id, Layer, LayerOptions, MediaType};
use edo::transform::{TransformImpl, TransformResult, TransformStatus};
use serde_json::json;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub const SCRIPTS: &[Script] = &[BUILD_KIT, OCIHELPER, RPM2KIT];

const METADATA: &str = "build/external-kits/external-kit-metadata.json";

pub struct KitTransform {
    addr: Addr,
    environment: Addr,
    cfg: KitConfig,
    arch: SupportedArch,
    build_id: (String, String),
    kits: Vec<ScopedSource>,
    sdk: Vec<ScopedSource>,
    packages: Vec<Addr>,
    local_kits: Vec<Addr>,
}

#[async_trait]
impl FromElement for KitTransform {
    type Error = super::Error;

    async fn new(element: &Element, ctx: &Context) -> Result<Self> {
        let cfg: KitConfig = config(element)?;
        let arch = target_arch(ctx.args())?;
        Ok(Self {
            addr: element.addr.clone(),
            environment: element
                .environment
                .clone()
                .map_or_else(|| addr(crate::lower::SDK_ISOLATED), Ok)?,
            arch,
            build_id: build_id(ctx.args()),
            kits: super::scope_sources(element, ctx, "kits", arch).await?,
            sdk: super::scope_sources(element, ctx, "sdk", arch).await?,
            packages: addrs(&cfg.packages)?,
            local_kits: addrs(&cfg.local_kits)?,
            cfg,
        })
    }
}

impl KitTransform {
    fn sources(&self) -> Vec<&ScopedSource> {
        self.kits.iter().chain(&self.sdk).collect()
    }

    fn all_depends(&self) -> Vec<Addr> {
        self.packages
            .iter()
            .chain(&self.local_kits)
            .cloned()
            .collect()
    }

    fn package_names(&self) -> Vec<String> {
        self.cfg.packages.iter().map(|p| p.name.clone()).collect()
    }

    /// The kit metadata document `rpm2kit` puts in the image label: the kit, its SDK, and the
    /// kits it depends on.
    async fn metadata(&self, env: &Environment) -> TransformResult<serde_json::Value> {
        let external: serde_json::Value = serde_json::from_slice(
            &env.read_bytes(Path::new(METADATA)).await?,
        )
        .map_err(|source| super::Error::Serialize {
            addr: self.addr.clone(),
            source,
        })?;
        let version = &self.cfg.project.release_version;
        let mut kits: Vec<serde_json::Value> = self
            .cfg
            .local_kits
            .iter()
            .map(|k| json!({ "name": k.name, "version": version, "vendor": self.cfg.kit.vendor }))
            .collect();
        for kit in external["kit"].as_array().into_iter().flatten() {
            kits.push(json!({
                "name": kit["name"],
                "version": kit["version"],
                "vendor": kit["vendor"],
            }));
        }
        Ok(json!({
            "name": self.cfg.kit.name,
            "version": version,
            "sdk": external["sdk"],
            "kit": kits,
            "packages": self.package_names(),
        }))
    }

    /// The repository `rpm2kit` writes, relative to the workspace.
    fn repo_dir(&self) -> PathBuf {
        PathBuf::from("output").join(self.arch.to_string())
    }

    /// Tars `entry` of the repository the way `rpm2kit` builds a content layer.
    async fn layer(
        &self,
        log: &Log,
        ctx: &Handle,
        env: &Environment,
        id: &Id,
        entry: &str,
    ) -> TransformResult<Layer> {
        let dir = self.repo_dir();
        let archive = PathBuf::from("layers").join(format!("{}.tar", entry.replace('/', "-")));
        let command = format!(
            "tar -cf {} --sort=name -C {} {}",
            edo::environment::shell_quote_path(&env.expand(&archive).await?),
            edo::environment::shell_quote_path(&env.expand(&dir).await?),
            edo::environment::shell_quote(entry),
        );
        snafu::ensure!(
            env.execute(log, id, Path::new("."), &command).await?,
            super::StageSnafu {
                addr: self.addr.clone(),
                command,
            }
        );
        let writer = ctx.storage().safe_start_layer().await?;
        env.read_stream(&archive, writer.clone()).await?;
        let layer = ctx
            .storage()
            .safe_finish_layer(
                &writer,
                &LayerOptions::builder()
                    .media_type(MediaType::Tar(Compression::None))
                    .platform(
                        ocilot::models::Platform::builder()
                            .os("linux")
                            .architecture(super::oci_arch(self.arch))
                            .build(),
                    )
                    .build(),
            )
            .await?;
        Ok(layer)
    }

    async fn run(&self, log: &Log, ctx: &Handle, env: &Environment) -> TransformResult<Artifact> {
        let id = self.get_unique_id(ctx).await?;
        let home = env.expand(Path::new("")).await?;
        let vars = vars(&self.cfg, self.arch, &self.build_id, &home);
        for step in steps(&home) {
            run_step(log, &id, env, &self.addr, &home, &step, &vars).await?;
        }

        let mut artifact = Artifact::builder()
            .config(
                Config::builder()
                    .id(id.clone())
                    .metadata(self.metadata(env).await?)
                    .build(),
            )
            .media_type(MediaType::Manifest)
            .build();
        env.create_dir(Path::new("layers")).await?;
        for package in self.package_names() {
            let entry = format!("Packages/{package}");
            let layer = self.layer(log, ctx, env, &id, &entry).await?;
            artifact.layers_mut().push(layer);
        }
        let layer = self.layer(log, ctx, env, &id, "repodata").await?;
        artifact.layers_mut().push(layer);
        // In `rpm2kit`'s order, so the image has its manifest.
        let layers = std::mem::take(artifact.layers_mut());
        let digests: Vec<String> = layers
            .iter()
            .map(|l| hex::encode(l.digest().hash()))
            .collect();
        for digest in bash_assoc_order(digests.iter().map(String::as_str)) {
            if let Some(i) = digests.iter().position(|d| d == digest) {
                artifact.layers_mut().push(layers[i].clone());
            }
        }
        ctx.storage().safe_save(&artifact).await?;
        Ok(artifact)
    }
}

/// `keys` in the order bash lists the keys of an associative array they were assigned to in
/// order, `${!array[@]}`. `rpm2kit` collects its layers that way, keyed by their sha256 hex, so
/// this is the order of its manifest's layers and its config's `diff_ids`.
///
/// Bash keeps the array in a table of 1024 buckets (`ASSOC_HASH_BUCKETS`) indexed by the
/// 32-bit FNV-1 hash of the key, puts each new key at the head of its bucket, and lists the
/// buckets in order. The table grows only past 2048 keys.
pub(crate) fn bash_assoc_order<'a>(keys: impl IntoIterator<Item = &'a str>) -> Vec<&'a str> {
    const BUCKETS: usize = 1024;
    let fnv1 = |s: &str| {
        s.bytes().fold(2_166_136_261u32, |h, b| {
            h.wrapping_mul(16_777_619) ^ u32::from(b)
        })
    };
    let mut buckets: Vec<Vec<&str>> = vec![Vec::new(); BUCKETS];
    for key in keys {
        let bucket = &mut buckets[fnv1(key) as usize & (BUCKETS - 1)];
        if !bucket.contains(&key) {
            bucket.insert(0, key);
        }
    }
    buckets.into_iter().flatten().collect()
}

/// The env `build-kit` and `rpm2kit` read. `home` is the workspace.
pub(crate) fn vars(
    cfg: &KitConfig,
    arch: SupportedArch,
    build_id: &(String, String),
    home: &Path,
) -> BTreeMap<String, String> {
    let (build_id, timestamp) = build_id;
    let names = |named: &[crate::lower::wire::Named]| {
        named
            .iter()
            .map(|n| n.name.clone())
            .collect::<Vec<_>>()
            .join(" ")
    };
    BTreeMap::from([
        ("ARCH".into(), arch.to_string()),
        ("KIT".into(), cfg.kit.name.clone()),
        ("VERSION_ID".into(), cfg.project.release_version.clone()),
        ("BUILD_ID".into(), build_id.clone()),
        ("BUILD_ID_TIMESTAMP".into(), timestamp.clone()),
        ("PACKAGE_DEPENDENCIES".into(), names(&cfg.packages)),
        ("VENDOR".into(), cfg.kit.vendor.clone()),
        ("LOCAL_KIT_DEPENDENCIES".into(), names(&cfg.local_kits)),
        (
            "EXTERNAL_KIT_METADATA_PATH".into(),
            home.join(METADATA).display().to_string(),
        ),
    ])
}

/// The scripts the build runs, as the `kitbuild` stage of `build.Dockerfile` runs them. `home`
/// is the workspace.
pub(crate) fn steps(home: &Path) -> Vec<Step> {
    vec![Step::root(
        BUILD_KIT,
        vec![
            format!("--rpms-dir={}", home.join("build/rpms").display()),
            format!("--output-dir={}", home.join("output").display()),
        ],
    )]
}

#[async_trait]
impl TransformImpl for KitTransform {
    async fn environment(&self) -> TransformResult<Addr> {
        Ok(self.environment.clone())
    }

    async fn get_unique_id(&self, ctx: &Handle) -> TransformResult<Id> {
        let mut id = UniqueId::new(&self.addr, &self.cfg)?;
        id.scripts(SCRIPTS)
            .steps(&steps(Path::new(super::ID_HOME)))
            .bytes("build-id", &self.build_id.0)
            .bytes("build-id-timestamp", &self.build_id.1);
        for dep in transform_ids(ctx, &self.addr, &self.all_depends()).await? {
            id.id(&dep);
        }
        for s in self.sources() {
            id.id(&s.source.cached_unique_id(ctx).await?);
        }
        let mut id = id.build(self.cfg.kit.name.clone(), self.arch);
        if let Ok(version) = semver::Version::parse(&self.cfg.project.release_version) {
            id = Id::builder()
                .name(id.name().to_string())
                .digest(id.digest().clone())
                .version(version)
                .arch(self.arch.to_string())
                .build();
        }
        Ok(id)
    }

    async fn depends(&self) -> TransformResult<Vec<Addr>> {
        Ok(self.all_depends())
    }

    async fn needs_prepare(&self, ctx: &Handle) -> TransformResult<bool> {
        needs_fetch(&self.sources(), ctx).await
    }

    async fn prepare(&self, log: &Log, ctx: &Handle) -> TransformResult<()> {
        cache_sources(&self.sources(), log, ctx).await
    }

    async fn stage(&self, log: &Log, ctx: &Handle, env: &Environment) -> TransformResult<()> {
        let id = self.get_unique_id(ctx).await?;
        stage_scripts(log, &id, env, &self.addr, Path::new(BIN), SCRIPTS).await?;
        env.create_dir(Path::new("output")).await?;
        env.create_dir(Path::new("build/rpms")).await?;
        for dep in transform_ids(ctx, &self.addr, &self.packages).await? {
            stage_id(ctx, env, dep, Path::new("build/rpms")).await?;
        }
        stage_external_kits(
            ctx,
            env,
            &self.kits,
            &self.cfg.project,
            self.sdk.first(),
            Path::new("build/external-kits"),
            self.arch,
        )
        .await?;
        Ok(())
    }

    async fn transform(&self, log: &Log, ctx: &Handle, env: &Environment) -> TransformStatus {
        status(log, self.run(log, ctx, env).await)
    }

    fn can_shell(&self) -> bool {
        true
    }

    fn shell(&self, env: &Environment) -> TransformResult<()> {
        env.shell(Path::new("."))?;
        Ok(())
    }
}

#[cfg(test)]
mod test {
    use super::*;

    /// The order matches the bash on this host, whose associative arrays work as the SDK's do.
    #[test]
    fn layer_order_matches_bash() {
        use sha2_0_11::{Digest, Sha256};
        for count in [1, 2, 7, 40, 300] {
            let keys: Vec<String> = (0..count)
                .map(|i| hex::encode(Sha256::digest(format!("layer {count} {i}"))))
                .collect();
            let script = format!(
                "declare -A L; for k in {}; do L[$k]=1; done; echo ${{!L[@]}}",
                keys.join(" ")
            );
            let out = std::process::Command::new("bash")
                .args(["-c", &script])
                .output()
                .unwrap();
            let bash = String::from_utf8(out.stdout).unwrap();
            let ours = bash_assoc_order(keys.iter().map(String::as_str)).join(" ");
            assert_eq!(ours, bash.trim(), "{count} keys");
        }
    }
}
