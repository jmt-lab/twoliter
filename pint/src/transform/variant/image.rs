//! The `variant-image` transform (`//variants/<v>`): the `imgbuild` stage of
//! `build.Dockerfile`, through `build-variant-image` (which runs `rpm2img` with `imghelper`,
//! `partyplanner`, and `guest-images-helper`). `rpm2img` runs `ukisys`, so the transform stages
//! the multicall tools (docs/pint/03).
//!
//! Workspace layout: `bin/` (scripts, tools, and `template.ovf`), `local/{rpms,sbom-rpms}/`
//! (the `variant-repo` artifact), `build/external-kits/` (external kits and
//! `external-kit-metadata.json`), `certs/` and `roles/` (read by `imghelper` from `$HOME`),
//! `sbkeys/`, `eif/`, `.aws/`, and `.config/aws-kms-pkcs11/` (links to the secrets edo mounts
//! under `/run/secrets/`, see [`crate::secrets`]), and `output/` (the images).

use super::super::{
    BIN, Result, ScopedSource, Step, UniqueId, addr, build_id, cache_sources, config, needs_fetch,
    run_step, save_dir, stage_external_kits, stage_id, stage_scripts, status, target_arch,
    transform_ids,
};
use super::variant_vars;
use crate::lower::wire::VariantConfig;
use crate::tools::stage::ToolsBinary;
use async_trait::async_trait;
use build_scripts::{
    BUILD_VARIANT_IMAGE, EIF_SIGN_HELPER, GUEST_IMAGES_HELPER, IMGHELPER, PARTYPLANNER, RPM2EIF,
    RPM2IMG, Script,
};
use buildsys::manifest::SupportedArch;
use edo::context::{Addr, Context, Element, FromElement, Handle, Log};
use edo::environment::{Attachment, Environment};
use edo::storage::{Artifact, Id};
use edo::transform::{TransformImpl, TransformResult, TransformStatus};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub const SCRIPTS: &[Script] = &[
    BUILD_VARIANT_IMAGE,
    EIF_SIGN_HELPER,
    GUEST_IMAGES_HELPER,
    IMGHELPER,
    PARTYPLANNER,
    RPM2EIF,
    RPM2IMG,
];

/// Where the images of guest variants are staged, relative to the workspace. Under it, each
/// guest is at the project-relative path that buildsys names in `GUEST_IMAGES`.
const GUESTS: &str = "guests";

/// The TUF root that `imghelper` installs for updog, relative to the project root. Without one,
/// the image gets a placeholder and cannot update; publishing (phase 4) provides the real one.
const ROOT_JSON: &str = "roles/root.json";

/// The container state `fetch-variant-rpms` leaves for the image stage.
const RPM_DBPATH: &str = "echo '%_dbpath %{_sharedstatedir}/rpm' >> /etc/rpm/macros";

/// The edo argument naming a CA bundle to install instead of the SDK's, as twoliter's
/// `BUILDSYS_CACERTS_BUNDLE_OVERRIDE` does.
pub const ARG_CACERTS_BUNDLE: &str = "cacerts-bundle";

fn tools() -> Result<ToolsBinary> {
    Ok(ToolsBinary::resolve()?)
}

/// The project files and secrets an image build (`variant-image`, `variant-repack`) stages
/// besides its inputs.
pub(crate) struct ImageFiles {
    root_json: Option<Vec<u8>>,
    ovf_template: Option<Vec<u8>>,
    ca_bundle: Option<Vec<u8>>,
    signing: crate::secrets::SigningConfig,
    secrets: crate::secrets::ImageSigning,
}

impl ImageFiles {
    pub fn load(element: &Element, ctx: &Context, cfg: &VariantConfig) -> Result<Self> {
        let read = |path: PathBuf| -> Result<Option<Vec<u8>>> {
            match std::fs::read(&path) {
                Ok(bytes) => Ok(Some(bytes)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(source) => Err(super::super::Error::Read { path, source }),
            }
        };
        // edo's project directory is the working directory, not `--project`.
        let root = match element.config.get(crate::lower::PROJECT_ROOT) {
            Some(serde_json::Value::String(root)) => PathBuf::from(root),
            _ => ctx.project_dir().to_path_buf(),
        };
        let ca_bundle = match ctx.args().get(ARG_CACERTS_BUNDLE) {
            Some(path) => {
                Some(
                    std::fs::read(path).map_err(|source| super::super::Error::Read {
                        path: path.into(),
                        source,
                    })?,
                )
            }
            None => None,
        };
        Ok(Self {
            root_json: read(root.join(ROOT_JSON))?,
            ovf_template: read(root.join(&cfg.variant.dir).join("template.ovf"))?,
            ca_bundle,
            signing: super::signing_config(element, &root, ctx.args())?,
            secrets: super::image_signing(cfg),
        })
    }

    /// The signing material, resolved when the image is built: edo creates every transform for
    /// any command, and only an image build needs a complete profile.
    pub fn secrets(&self) -> Result<crate::secrets::SecretSet> {
        Ok(crate::secrets::image_secrets(&self.signing, self.secrets)?)
    }

    pub fn hash(&self, id: &mut UniqueId) -> Result<()> {
        id.bytes("root-json", self.root_json.as_deref().unwrap_or_default())
            .bytes(
                "ovf-template",
                self.ovf_template.as_deref().unwrap_or_default(),
            )
            .bytes("ca-bundle", self.ca_bundle.as_deref().unwrap_or_default())
            .secrets(&self.secrets()?.identities());
        Ok(())
    }

    /// The tools and the secrets.
    pub fn attachments(&self) -> Result<Vec<Attachment>> {
        let mut attachments = tools()?.attachments();
        attachments.extend(self.secrets()?.attachments());
        Ok(attachments)
    }

    /// Stages the scripts and tools into `bin/`, the OVF template, the CA bundle, the TUF root,
    /// and the links to the secrets.
    pub async fn stage(
        &self,
        log: &Log,
        id: &Id,
        env: &Environment,
        from: &Addr,
        scripts: &[Script],
    ) -> TransformResult<()> {
        let bin = Path::new(BIN);
        stage_scripts(log, id, env, from, bin, scripts).await?;
        tools()?
            .stage(log, id, env, bin)
            .await
            .map_err(super::super::Error::from)?;
        if let Some(ovf) = &self.ovf_template {
            env.write_bytes(&bin.join("template.ovf"), ovf).await?;
        }
        if let Some(bundle) = &self.ca_bundle {
            env.create_dir(Path::new("certs")).await?;
            env.write_bytes(Path::new("certs/ca-bundle.crt"), bundle)
                .await?;
        }
        // `imghelper` writes derived files next to the Secure Boot keys, and a zeroed shim
        // certificate when Secure Boot is off, so `sbkeys/` is a directory of links.
        env.create_dir(Path::new("sbkeys")).await?;
        super::super::stage_secret_links(log, id, env, from, &self.secrets()?).await?;
        env.create_dir(Path::new("roles")).await?;
        let root_json = self.root_json.as_deref().unwrap_or(b"{}");
        env.write_bytes(Path::new("roles/root.json"), root_json)
            .await?;
        Ok(())
    }
}

pub struct ImageTransform {
    addr: Addr,
    environment: Addr,
    cfg: VariantConfig,
    arch: SupportedArch,
    build_id: (String, String),
    kits: Vec<ScopedSource>,
    sdk: Vec<ScopedSource>,
    repo: Addr,
    guests: Vec<Addr>,
    files: ImageFiles,
}

#[async_trait]
impl FromElement for ImageTransform {
    type Error = super::super::Error;

    async fn new(element: &Element, ctx: &Context) -> Result<Self> {
        let cfg: VariantConfig = config(element)?;
        let arch = target_arch(ctx.args())?;
        Ok(Self {
            addr: element.addr.clone(),
            environment: element
                .environment
                .clone()
                .map_or_else(|| addr(crate::lower::SDK_ISOLATED), Ok)?,
            arch,
            build_id: build_id(ctx.args()),
            kits: super::super::scope_sources(element, ctx, "kits", arch).await?,
            sdk: super::super::scope_sources(element, ctx, "sdk", arch).await?,
            repo: addr(&cfg.repo)?,
            guests: cfg
                .guests
                .iter()
                .map(|g| addr(&g.addr))
                .collect::<Result<_>>()?,
            files: ImageFiles::load(element, ctx, &cfg)?,
            cfg,
        })
    }
}

impl ImageTransform {
    fn sources(&self) -> Vec<&ScopedSource> {
        self.kits.iter().chain(&self.sdk).collect()
    }

    /// The repo, then the guests in `guest-images` order.
    fn all_depends(&self) -> Vec<Addr> {
        std::iter::once(&self.repo)
            .chain(&self.guests)
            .cloned()
            .collect()
    }

    async fn run(&self, log: &Log, ctx: &Handle, env: &Environment) -> TransformResult<Artifact> {
        super::check_arch(&self.addr, &self.cfg, self.arch)?;
        let id = self.get_unique_id(ctx).await?;
        let home = env.expand(Path::new("")).await?;
        let vars = vars(&self.cfg, self.arch, &self.build_id, &home).map_err(|e| {
            super::super::Error::Invalid {
                addr: self.addr.clone(),
                message: e.to_string(),
            }
        })?;
        // `imgbuild` builds on the `repobuild` container, where `fetch-variant-rpms` set the
        // RPM database path that `rpm2img` installs with.
        snafu::ensure!(
            env.execute_privileged(log, &id, Path::new("."), RPM_DBPATH)
                .await?,
            super::super::StageSnafu {
                addr: self.addr.clone(),
                command: RPM_DBPATH,
            }
        );
        for step in steps(&home) {
            run_step(log, &id, env, &self.addr, &home, &step, &vars).await?;
        }
        save_dir(ctx, env, &id, Path::new("output"), self.arch, None).await
    }
}

/// The staged directories `build-variant-image` takes as flags, relative to the workspace.
const DIRS: [(&str, &str); 4] = [
    ("package-dir", "local/rpms"),
    ("sbom-package-dir", "local/sbom-rpms"),
    ("output-dir", "output"),
    ("external-kits-dir", "build/external-kits"),
];

/// `<guest>:<install-path>:build/images/<arch>-<guest>/<version-full>` for each guest, one per
/// line, as buildsys's `new_variant` formats `GUEST_IMAGES`.
pub(crate) fn guest_images(
    cfg: &VariantConfig,
    arch: SupportedArch,
    build_id: &(String, String),
) -> String {
    cfg.guests
        .iter()
        .map(|g| {
            format!(
                "{}:{}:{}",
                g.name,
                g.install_path.display(),
                guest_dir(cfg, arch, build_id, &g.name).display()
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Where buildsys leaves the images of `guest`, relative to the project root.
fn guest_dir(
    cfg: &VariantConfig,
    arch: SupportedArch,
    build_id: &(String, String),
    guest: &str,
) -> PathBuf {
    Path::new("build/images")
        .join(format!("{arch}-{guest}"))
        .join(format!("{}-{}", cfg.project.release_version, build_id.0))
}

/// The env `build-variant-image`, `rpm2img`, `rpm2eif`, and `imghelper` read, as buildsys passes
/// them. `home` is the workspace.
pub(crate) fn vars(
    cfg: &VariantConfig,
    arch: SupportedArch,
    build_id: &(String, String),
    home: &Path,
) -> std::result::Result<BTreeMap<String, String>, bottlerocket_variant::error::Error> {
    let mut vars = variant_vars(cfg)?;
    let guests = guest_images(cfg, arch, build_id);
    let (build_id, timestamp) = build_id;
    vars.extend([
        ("ARCH".to_string(), arch.to_string()),
        ("VARIANT_NAME".into(), cfg.variant.name.clone()),
        ("BUILD_ID".into(), build_id.clone()),
        ("BUILD_ID_TIMESTAMP".into(), timestamp.clone()),
        ("SOURCE_DATE_EPOCH".into(), timestamp.clone()),
        ("IMAGE_NAME".into(), "bottlerocket".into()),
        ("PRETTY_NAME".into(), "Bottlerocket OS".into()),
        ("GUEST_IMAGES".into(), guests),
        (
            "GUEST_IMAGES_ROOT".into(),
            home.join(GUESTS).display().to_string(),
        ),
        (
            "TWOLITER_VERSION".into(),
            format!("pint-{}", env!("CARGO_PKG_VERSION")),
        ),
    ]);
    Ok(vars)
}

/// The scripts the build runs, as the `imgbuild` stage of `build.Dockerfile` runs them. `home`
/// is the workspace.
pub(crate) fn steps(home: &Path) -> Vec<Step> {
    let mut args: Vec<String> = DIRS
        .iter()
        .map(|(flag, dir)| format!("--{flag}={}", home.join(dir).display()))
        .collect();
    args.push(format!(
        "--ovf-template={}",
        home.join(BIN).join("template.ovf").display()
    ));
    vec![Step::root(BUILD_VARIANT_IMAGE, args)]
}

#[async_trait]
impl TransformImpl for ImageTransform {
    async fn environment(&self) -> TransformResult<Addr> {
        Ok(self.environment.clone())
    }

    async fn get_unique_id(&self, ctx: &Handle) -> TransformResult<Id> {
        let mut id = UniqueId::new(&self.addr, &self.cfg)?;
        id.scripts(SCRIPTS)
            .steps(&steps(Path::new(super::super::ID_HOME)))
            .bytes("setup", RPM_DBPATH)
            .tools()
            .bytes("build-id", &self.build_id.0)
            .bytes("build-id-timestamp", &self.build_id.1);
        self.files.hash(&mut id)?;
        for dep in transform_ids(ctx, &self.addr, &self.all_depends()).await? {
            id.id(&dep);
        }
        for s in self.sources() {
            id.id(&s.source.cached_unique_id(ctx).await?);
        }
        Ok(id.build(format!("{}-image", self.cfg.variant.name), self.arch))
    }

    async fn depends(&self) -> TransformResult<Vec<Addr>> {
        Ok(self.all_depends())
    }

    /// The tools are resolved, and preflighted, only when the image is built.
    async fn attachments(&self, _ctx: &Handle) -> TransformResult<Vec<Attachment>> {
        Ok(self.files.attachments()?)
    }

    async fn needs_prepare(&self, ctx: &Handle) -> TransformResult<bool> {
        needs_fetch(&self.sources(), ctx).await
    }

    async fn prepare(&self, log: &Log, ctx: &Handle) -> TransformResult<()> {
        cache_sources(&self.sources(), log, ctx).await
    }

    async fn stage(&self, log: &Log, ctx: &Handle, env: &Environment) -> TransformResult<()> {
        let id = self.get_unique_id(ctx).await?;
        self.files.stage(log, &id, env, &self.addr, SCRIPTS).await?;
        for (_, dir) in DIRS {
            env.create_dir(Path::new(dir)).await?;
        }
        for repo in transform_ids(ctx, &self.addr, std::slice::from_ref(&self.repo)).await? {
            stage_id(ctx, env, repo, Path::new("local")).await?;
        }
        for (guest, image) in self
            .cfg
            .guests
            .iter()
            .zip(transform_ids(ctx, &self.addr, &self.guests).await?)
        {
            // The artifact holds `<version-full>/`, as `rpm2img` writes it.
            let dir = Path::new(GUESTS).join(guest_dir(
                &self.cfg,
                self.arch,
                &self.build_id,
                &guest.name,
            ));
            stage_id(ctx, env, image, dir.parent().unwrap_or(&dir)).await?;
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

    /// The host's config, from the reference project whose `wrapper-variant` embeds
    /// `inner-variant`.
    fn wrapper() -> (VariantConfig, edo::context::Element) {
        let (_dir, root) = crate::test_util::project_copy("guest-images-kit");
        let model = crate::load::load(&root, &Default::default()).unwrap().model;
        let schema = crate::lower::to_edo(&model).unwrap();
        let element =
            schema.transforms()[&Addr::parse("//variants/wrapper-variant").unwrap()].clone();
        (element.get().unwrap(), element)
    }

    #[test]
    fn guests_become_dependencies_and_guest_images() {
        let (cfg, _) = wrapper();
        assert_eq!(cfg.guests.len(), 1);
        assert_eq!(cfg.guests[0].addr, "//variants/inner-variant");
        let build_id = ("0123abcd".to_string(), "1700000000".to_string());
        let vars = vars(&cfg, SupportedArch::X86_64, &build_id, Path::new("/root")).unwrap();
        // As buildsys's `new_variant` formats it.
        assert_eq!(
            vars["GUEST_IMAGES"],
            format!(
                "inner-variant:/usr/share/bottlerocket/guests/inner:\
                 build/images/x86_64-inner-variant/{}-0123abcd",
                cfg.project.release_version
            )
        );
        assert_eq!(vars["GUEST_IMAGES_ROOT"], "/root/guests");
        // `rpm2eif` requires it.
        assert_eq!(vars["VARIANT_NAME"], "wrapper-variant");
    }

    #[test]
    fn eif_variants_stage_the_eif_scripts() {
        for script in [RPM2EIF, EIF_SIGN_HELPER] {
            assert!(SCRIPTS.contains(&script), "{} is not staged", script.name);
        }
        assert!(!RPM2EIF.body.contains("/host/build/tools"));
    }
}
