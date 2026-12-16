//! Where host commands find build outputs (docs/pint/10 "Artifact locations"): copied out of edo
//! storage into a staging directory by default, or read from twoliter's `build/` layout with
//! `--from-legacy-layout`. Files are named as twoliter's `Makefile.toml` names them, so pubsys
//! gets the paths its tasks pass it.

use super::context::create_context;
use super::export::{self, BUILD_DIR, LegacyLayout};
use super::{Args, Error, UnknownSnafu};
use crate::load::legacy::makefile;
use crate::model::{KitName, ProjectModel, Variant};
use edo::context::{Context, LockMode};
use snafu::OptionExt;
use std::path::{Path, PathBuf};

/// `BUILDSYS_NAME`: the prefix of every image file name.
pub const IMAGE_NAME: &str = "bottlerocket";

/// Selects a variant build: `BUILDSYS_VARIANT`, `BUILDSYS_VERSION_IMAGE`, and
/// `BUILDSYS_VERSION_BUILD`, and where its files are.
#[derive(clap::Args, Debug, Clone)]
pub struct BuildOpts {
    /// The variant (`BUILDSYS_VARIANT`).
    #[arg(long)]
    pub variant: String,
    /// The image version (`BUILDSYS_VERSION_IMAGE`); defaults to the project's release version.
    #[arg(long = "version", value_name = "VERSION")]
    pub version: Option<String>,
    /// The build id (`BUILDSYS_VERSION_BUILD`); defaults to the latest commit's, as for
    /// `pint build`.
    #[arg(long = "build-id")]
    pub build_id: Option<String>,
    /// Read the build's files from twoliter's `build/` layout instead of edo storage.
    #[arg(long)]
    pub from_legacy_layout: bool,
}

/// The names `Makefile.toml` gives the files of one variant build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Naming {
    pub variant: String,
    pub arch: String,
    pub version: String,
    pub build_id: String,
}

impl Naming {
    /// `BUILDSYS_VERSION_FULL`
    pub fn version_full(&self) -> String {
        format!("{}-{}", self.version, self.build_id)
    }

    /// `BUILDSYS_NAME_VARIANT`
    pub fn name_variant(&self) -> String {
        format!("{IMAGE_NAME}-{}-{}", self.variant, self.arch)
    }

    /// `BUILDSYS_NAME_VERSION`
    pub fn name_version(&self) -> String {
        format!("{IMAGE_NAME}-{}", self.version_full())
    }

    /// `BUILDSYS_NAME_FULL`
    pub fn name_full(&self) -> String {
        format!("{}-{}", self.name_variant(), self.version_full())
    }

    /// `BUILDSYS_NAME_FRIENDLY`
    pub fn name_friendly(&self) -> String {
        format!("{}-v{}", self.name_variant(), self.version)
    }
}

/// `BUILDSYS_VARIANT_DIR` of one build and the files in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VariantDir {
    pub dir: PathBuf,
    pub naming: Naming,
}

impl VariantDir {
    pub fn new(layout: &LegacyLayout, naming: Naming) -> Self {
        let dir = layout.variant_dir(&naming.arch, &naming.variant, &naming.version_full());
        Self { dir, naming }
    }

    /// `BUILDSYS_OUTPUT_DIR`, which holds the variant's builds.
    pub fn output_dir(&self) -> &Path {
        self.dir.parent().unwrap_or(&self.dir)
    }

    fn full(&self, suffix: &str) -> PathBuf {
        self.dir
            .join(format!("{}{suffix}", self.naming.name_full()))
    }

    fn friendly(&self, suffix: &str) -> PathBuf {
        self.dir
            .join(format!("{}{suffix}", self.naming.name_friendly()))
    }

    pub fn root_image(&self) -> PathBuf {
        self.full("-root.ext4.lz4")
    }
    pub fn hash_image(&self) -> PathBuf {
        self.full("-root.verity.lz4")
    }
    pub fn boot_image(&self) -> PathBuf {
        self.full("-boot.ext4.lz4")
    }
    pub fn os_disk(&self) -> PathBuf {
        self.full(".img.lz4")
    }
    pub fn os_disk_friendly(&self) -> PathBuf {
        self.friendly(".img.lz4")
    }
    pub fn data_disk(&self) -> PathBuf {
        self.full("-data.img.lz4")
    }
    pub fn data_disk_friendly(&self) -> PathBuf {
        self.friendly("-data.img.lz4")
    }
    pub fn migrations(&self) -> PathBuf {
        self.full("-migrations.tar")
    }
    pub fn no_migrations(&self) -> PathBuf {
        self.dir.join(".no-migrations")
    }
    /// `BUILDSYS_KMOD_KIT_PATH`
    pub fn kmod_kit(&self) -> PathBuf {
        let n = &self.naming;
        self.dir.join(format!(
            "{}-{}-kmod-kit-v{}.tar.xz",
            n.variant, n.arch, n.version
        ))
    }
    /// `BUILDSYS_NO_KMOD_KIT_PATH`
    pub fn no_kmod_kit(&self) -> PathBuf {
        self.dir.join(".no-kmod-kit")
    }
    /// `BUILDSYS_OVA_PATH`, the OVA a repo links.
    pub fn repo_ova(&self) -> PathBuf {
        self.friendly(".ova")
    }
    /// The OVA `upload-ova` uploads.
    pub fn ova(&self) -> PathBuf {
        self.full(".ova")
    }
    /// The AMI registration output, `-${AMI_DATA_FILE_SUFFIX}`.
    pub fn amis(&self) -> PathBuf {
        self.full("-amis.json")
    }
    /// The link to the newest AMI registration output.
    pub fn amis_latest(&self) -> PathBuf {
        self.dir
            .join(format!("{}-amis.json", self.naming.name_variant()))
    }
    /// The SSM parameter output, `-${SSM_DATA_FILE_SUFFIX}`.
    pub fn ssm_params(&self) -> PathBuf {
        self.full("-ssm-params.json")
    }
}

/// `BUILDSYS_BUILD_DIR` of the project at `root`.
pub fn build_dir(root: &Path) -> PathBuf {
    PathBuf::from(
        makefile::env(BUILD_DIR, root)
            .unwrap_or_else(|| panic!("Makefile.toml defines {BUILD_DIR} statically")),
    )
}

/// A variant build as a host command sees it.
pub struct Build {
    pub model: ProjectModel,
    pub variant: Variant,
    /// Where the build's files are read from.
    pub inputs: VariantDir,
    /// Where the files host commands write go (the AMI and SSM outputs): always the project's
    /// `build/` layout, as twoliter's tasks write them, so later commands find them.
    pub outputs: VariantDir,
    /// The staging directory the inputs and any generated files are in, removed on drop.
    pub staging: tempfile::TempDir,
}

/// A staging directory in the project, next to its other outputs: images can be gigabytes, too
/// big for a tmpfs `/tmp`.
pub fn staging(model: &ProjectModel) -> crate::Result<tempfile::TempDir> {
    let root = &model.root;
    Ok(tempfile::Builder::new()
        .prefix(".pint-publish-")
        .tempdir_in(root)
        .map_err(|e| Error::Export {
            path: root.clone(),
            message: format!("failed to create a staging directory: {e}"),
        })?)
}

/// The extra edo arguments selecting `opts`'s build id.
fn extra(opts: &BuildOpts) -> Vec<(String, String)> {
    opts.build_id
        .iter()
        .map(|id| (crate::transform::ARG_BUILD_ID.to_string(), id.clone()))
        .collect()
}

/// Loads the project without an edo context, for commands that read no storage.
pub fn load(args: &Args) -> crate::Result<ProjectModel> {
    let project = crate::load::load(&args.root()?, &args.load_options())?;
    super::warn(&project.warnings);
    Ok(project.model)
}

fn variant_of(model: &ProjectModel, name: &str) -> crate::Result<Variant> {
    Ok(model
        .variants
        .get(name)
        .context(UnknownSnafu {
            what: "variant",
            name,
        })?
        .clone())
}

/// The naming of `opts`'s build, with the build id and arch `args` select as `pint build` does.
pub fn naming(args: &Args, model: &ProjectModel, opts: &BuildOpts) -> crate::Result<Naming> {
    let vars = super::variables(args, extra(opts), &model.root);
    let arch = crate::transform::target_arch(&vars).map_err(|e| Error::Arch {
        message: e.to_string(),
    })?;
    let (build_id, _) = crate::transform::build_id(&vars);
    Ok(Naming {
        variant: opts.variant.clone(),
        arch: arch.to_string(),
        version: opts
            .version
            .clone()
            .unwrap_or_else(|| model.release_version.clone()),
        build_id,
    })
}

/// The build `opts` selects. With `need_inputs`, its files are found: copied from edo storage
/// into the staging directory, or in `build/` with `--from-legacy-layout`.
pub async fn variant(args: &Args, opts: &BuildOpts, need_inputs: bool) -> crate::Result<Build> {
    variant_in(args, opts, need_inputs, false).await
}

/// [`variant`] with its files, when they come from edo storage, copied into the project's
/// `build/` layout instead of the staging directory: for outputs that keep referring to them
/// after the command, such as a repo's link targets.
pub async fn variant_exported(args: &Args, opts: &BuildOpts) -> crate::Result<Build> {
    variant_in(args, opts, true, true).await
}

async fn variant_in(
    args: &Args,
    opts: &BuildOpts,
    need_inputs: bool,
    exported: bool,
) -> crate::Result<Build> {
    let model = load(args)?;
    let variant = variant_of(&model, &opts.variant)?;
    let naming = naming(args, &model, opts)?;
    let staging = staging(&model)?;
    let outputs = VariantDir::new(&LegacyLayout::new(&model.root), naming.clone());
    let inputs = if !need_inputs || opts.from_legacy_layout {
        super::context::init_logging(args, &model).await?;
        outputs.clone()
    } else {
        if naming.version != model.release_version {
            return Err(Error::Export {
                path: model.root.clone(),
                message: format!(
                    "--version {} is not the project's version {}; a build in edo \
                     storage has the project's version, so pass --from-legacy-layout to \
                     publish another one",
                    naming.version, model.release_version
                ),
            }
            .into());
        }
        let (ctx, model) = context(args, &crate::lower::variant_addr(&opts.variant), opts).await?;
        let layout = if exported {
            LegacyLayout::new(&model.root)
        } else {
            LegacyLayout::under(&model.root, staging.path())
        };
        let dir = export::export_variant(&ctx, &model, &opts.variant, &layout).await?;
        let inputs = VariantDir::new(&layout, naming.clone());
        debug_assert_eq!(inputs.dir, dir);
        inputs
    };
    Ok(Build {
        model,
        variant,
        inputs,
        outputs,
        staging,
    })
}

async fn context(
    args: &Args,
    target: &str,
    opts: &BuildOpts,
) -> crate::Result<(Context, ProjectModel)> {
    create_context(args, target, extra(opts), LockMode::Locked).await
}

/// The directory of local kit `name` with its OCI archives for `arches`, as `publish-kit`
/// reads `build/kits/<kit>`: copied from edo storage into `staging`, one build per arch, or
/// `build/kits/<kit>` itself with `--from-legacy-layout`. Arches with no build are skipped.
pub async fn kit(
    args: &Args,
    model: &ProjectModel,
    name: &KitName,
    opts: &BuildOpts,
    arches: &[&str],
    staging: &Path,
) -> crate::Result<PathBuf> {
    let kit = model.kits.get(name).context(UnknownSnafu {
        what: "local kit",
        name: name.to_string(),
    })?;
    if opts.from_legacy_layout {
        super::context::init_logging(args, model).await?;
        return Ok(buildsys::layout::kit_dir(
            &LegacyLayout::new(&model.root).kits,
            &kit.name,
        ));
    }
    if let Some(version) = opts
        .version
        .as_ref()
        .filter(|v| **v != model.release_version)
    {
        return Err(Error::Export {
            path: model.root.clone(),
            message: format!(
                "--version {version} is not the project's version {}; a kit in edo storage has \
                 the project's version, so pass --from-legacy-layout to publish another one",
                model.release_version
            ),
        }
        .into());
    }
    let layout = LegacyLayout::under(&model.root, staging);
    let at = crate::lower::kit_addr(&kit.vendor, &kit.name);
    for arch in arches {
        let mut extra = extra(opts);
        extra.push((crate::transform::ARG_ARCH.to_string(), arch.to_string()));
        let (ctx, model) = create_context(args, &at, extra, LockMode::Locked).await?;
        // Publish the arches that were built, as `publish-kit` does.
        if export::is_built(&ctx, &at).await? {
            export::export_kit(&ctx, &model, name, &layout).await?;
        } else {
            tracing::info!("kit `{name}` is not built for {arch}; skipping it");
        }
    }
    Ok(buildsys::layout::kit_dir(&layout.kits, &kit.name))
}

#[cfg(test)]
mod test {
    use super::*;

    fn naming() -> Naming {
        Naming {
            variant: "aws-dev".into(),
            arch: "x86_64".into(),
            version: "1.2.3".into(),
            build_id: "abcdef12".into(),
        }
    }

    /// The names `Makefile.toml`'s `[env.development]` gives the files.
    #[test]
    fn names_match_makefile() {
        let n = naming();
        assert_eq!(n.version_full(), "1.2.3-abcdef12");
        assert_eq!(n.name_variant(), "bottlerocket-aws-dev-x86_64");
        assert_eq!(n.name_version(), "bottlerocket-1.2.3-abcdef12");
        assert_eq!(n.name_full(), "bottlerocket-aws-dev-x86_64-1.2.3-abcdef12");
        assert_eq!(n.name_friendly(), "bottlerocket-aws-dev-x86_64-v1.2.3");

        let (_dir, root) = crate::test_util::project_copy("local-kit");
        let dir = VariantDir::new(&LegacyLayout::new(&root), n);
        let base = root.join("build/images/x86_64-aws-dev/1.2.3-abcdef12");
        assert_eq!(dir.dir, base);
        assert_eq!(dir.output_dir(), root.join("build/images/x86_64-aws-dev"));
        let full = "bottlerocket-aws-dev-x86_64-1.2.3-abcdef12";
        assert_eq!(dir.root_image(), base.join(format!("{full}-root.ext4.lz4")));
        assert_eq!(
            dir.hash_image(),
            base.join(format!("{full}-root.verity.lz4"))
        );
        assert_eq!(dir.amis(), base.join(format!("{full}-amis.json")));
        assert_eq!(
            dir.amis_latest(),
            base.join("bottlerocket-aws-dev-x86_64-amis.json")
        );
        assert_eq!(
            dir.kmod_kit(),
            base.join("aws-dev-x86_64-kmod-kit-v1.2.3.tar.xz")
        );
        assert_eq!(
            dir.repo_ova(),
            base.join("bottlerocket-aws-dev-x86_64-v1.2.3.ova")
        );
        assert_eq!(dir.ova(), base.join(format!("{full}.ova")));
        assert_eq!(build_dir(&root), root.join("build"));
    }

    /// A staged layout has the project's shape under the staging directory.
    #[test]
    fn staged_layout_mirrors_build() {
        let (dir, root) = crate::test_util::project_copy("local-kit");
        let staged = LegacyLayout::under(&root, dir.path());
        let project = LegacyLayout::new(&root);
        for (staged, project) in [
            (&staged.packages, &project.packages),
            (&staged.kits, &project.kits),
            (&staged.images, &project.images),
            (&staged.external_kits, &project.external_kits),
        ] {
            assert_eq!(
                staged.strip_prefix(dir.path()).unwrap(),
                project.strip_prefix(root.join("build")).unwrap()
            );
        }
    }
}
