//! `pint publish`: twoliter's publish tasks as library calls (docs/pint/10).
//!
//! Each subcommand's options are named after the pubsys option they feed, and default to what
//! `Makefile.toml` passes from its `PUBLISH_*`/`BUILDSYS_*` variables, so the release process
//! drives pint with the inputs it gives twoliter. pint fills in the paths to the build's files
//! (see [`super::artifacts`]); every one can be overridden. pubsys's arguments are built with
//! pubsys's own clap definitions, from the strings the task would pass, so their parsing (dates,
//! files read at parse time, AWS arch names) is pubsys's.

use super::artifacts::{self, Build, BuildOpts, Naming};
use super::{Args, Error as CliError};
use crate::model::ProjectModel;
use crate::publish::{self, Error, InfraConfigSnafu, MissingSnafu, PubsysSnafu};
use clap::{ArgAction, Parser, Subcommand};
use snafu::{ResultExt, ensure};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// `PUBLISH_INFRA_CONFIG_PATH`, relative to the project.
const INFRA_TOML: &str = "Infra.toml";
/// `PUBLISH_EXPIRATION_POLICY_PATH`, relative to the project.
const EXPIRATION_POLICY: &str = "tools/pubsys/policies/repo-expiration/2w-2w-1w.toml";
/// `PUBLISH_SSM_TEMPLATES_PATH`, relative to the project.
const SSM_TEMPLATES: &str = "tools/pubsys/policies/ssm/defaults.toml";
/// `VMWARE_IMPORT_SPEC_PATH`, relative to the project.
const VMWARE_IMPORT_SPEC: &str = "tools/pubsys/support/vmware/import_spec.template";
/// `BUILDSYS_RELEASE_CONFIG_PATH`, relative to the project.
const RELEASE_TOML: &str = "Release.toml";
/// `REPO_METADATA_EXPIRING_WITHIN`
const EXPIRING_WITHIN: &str = "3 days";

#[derive(Parser, Debug)]
pub struct Publish {
    /// The infra config (`PUBLISH_INFRA_CONFIG_PATH`); defaults to `<project>/Infra.toml`.
    #[arg(long, global = true, visible_alias = "infra-config")]
    pub infra_config_path: Option<PathBuf>,
    #[command(subcommand)]
    pub command: PublishCommand,
}

#[derive(Subcommand, Debug)]
pub enum PublishCommand {
    /// Create, or download from Infra.toml, a repo's TUF root role and signing key
    /// (`publish-setup`).
    SetupTuf(SetupTuf),
    /// Build, validate, refresh, and fetch from TUF repos.
    #[command(subcommand)]
    Repo(RepoCommand),
    /// Register, share, and validate AMIs.
    #[command(subcommand)]
    Ami(AmiCommand),
    /// Set, promote, and validate SSM parameters.
    #[command(subcommand)]
    Ssm(SsmCommand),
    /// Upload OVAs to VMware.
    #[command(subcommand)]
    Ova(OvaCommand),
    /// Push a local kit to its vendor's registry (`publish-kit`).
    Kit(KitArgs),
}

/// A repo of Infra.toml and its root role.
#[derive(clap::Args, Debug, Clone)]
pub struct RepoRole {
    /// Use this named repo infrastructure from Infra.toml (`PUBLISH_REPO`).
    #[arg(long, default_value = "default")]
    pub repo: String,
    /// The repo's root role (`PUBLISH_REPO_ROOT_JSON`); defaults to
    /// `<project>/roles/<repo>.root.json`.
    #[arg(long)]
    pub root_role_path: Option<PathBuf>,
}

impl RepoRole {
    fn root_role(&self, root: &Path) -> PathBuf {
        (self.root_role_path.clone())
            .unwrap_or_else(|| root.join("roles").join(format!("{}.root.json", self.repo)))
    }
}

/// The key a repo is signed with when Infra.toml names none.
#[derive(clap::Args, Debug, Clone)]
pub struct RepoKey {
    /// The signing key to use, or generate, when Infra.toml names none (`PUBLISH_REPO_KEY`);
    /// defaults to `<project>/keys/<repo>.pem`.
    #[arg(long)]
    pub default_key_path: Option<PathBuf>,
}

impl RepoKey {
    fn key(&self, root: &Path, repo: &str) -> PathBuf {
        (self.default_key_path.clone())
            .unwrap_or_else(|| root.join("keys").join(format!("{repo}.pem")))
    }
}

/// A variant build named without its files.
#[derive(clap::Args, Debug, Clone)]
pub struct NameOpts {
    /// The variant (`BUILDSYS_VARIANT`).
    #[arg(long)]
    pub variant: String,
    /// The image version (`BUILDSYS_VERSION_IMAGE`); defaults to the project's release version.
    #[arg(long)]
    pub version: Option<String>,
    /// The build id (`BUILDSYS_VERSION_BUILD`); defaults to the latest commit's.
    #[arg(long)]
    pub build_id: Option<String>,
}

impl From<&NameOpts> for BuildOpts {
    fn from(n: &NameOpts) -> Self {
        BuildOpts {
            variant: n.variant.clone(),
            version: n.version.clone(),
            build_id: n.build_id.clone(),
            from_legacy_layout: true,
        }
    }
}

#[derive(clap::Args, Debug)]
pub struct SetupTuf {
    #[command(flatten)]
    pub role: RepoRole,
    #[command(flatten)]
    pub key: RepoKey,
    /// Continue when there is a root role but no key for it (`publish-setup-without-key`).
    #[arg(long, visible_alias = "allow-missing-key")]
    pub without_key: bool,
}

#[derive(Subcommand, Debug)]
pub enum RepoCommand {
    /// Build a TUF repo of a variant build (`repo`).
    Build(RepoBuild),
    /// Validate a TUF repo (`validate-repo`).
    Validate(RepoValidate),
    /// Refresh a TUF repo's non-root metadata (`refresh-repo`).
    Refresh(RepoRefresh),
    /// Check a TUF repo for metadata about to expire (`check-repo-expirations`).
    CheckExpirations(RepoCheckExpirations),
    /// Download a variant's images from a TUF repo (`fetch-variant`, `fetch-friendly-variant`,
    /// `fetch-ova`).
    FetchVariant(FetchVariant),
}

#[derive(clap::Args, Debug)]
pub struct RepoBuild {
    #[command(flatten)]
    pub build: BuildOpts,
    #[command(flatten)]
    pub role: RepoRole,
    #[command(flatten)]
    pub key: RepoKey,
    /// The boot image; defaults to the build's, unless the variant boots a UKI.
    #[arg(long)]
    pub boot_image: Option<PathBuf>,
    /// The root image; defaults to the build's.
    #[arg(long)]
    pub root_image: Option<PathBuf>,
    /// The verity hash image; defaults to the build's.
    #[arg(long)]
    pub hash_image: Option<PathBuf>,
    /// Link this file into the repo's targets. Repeatable; replaces the build's disk images,
    /// OVA, and kmod kit.
    #[arg(long = "link-target")]
    pub link_targets: Vec<PathBuf>,
    /// Copy this file into the repo's targets. Repeatable; replaces the build's migrations.
    #[arg(long = "copy-target")]
    pub copy_targets: Vec<PathBuf>,
    /// The metadata expiration policy (`PUBLISH_EXPIRATION_POLICY_PATH`).
    #[arg(long)]
    pub repo_expiration_policy_path: Option<PathBuf>,
    /// The release config (`BUILDSYS_RELEASE_CONFIG_PATH`); defaults to `<project>/Release.toml`.
    #[arg(long)]
    pub release_config_path: Option<PathBuf>,
    /// The update wave policy (`PUBLISH_WAVE_POLICY_PATH`); defaults to the default waves.
    #[arg(long)]
    pub wave_policy_path: Option<PathBuf>,
    /// When waves and expirations start (`RELEASE_START_TIME`): RFC 3339, or `in 3 days`.
    #[arg(long)]
    pub release_start_time: Option<String>,
    /// Where to write the repo (`PUBLISH_REPO_OUTPUT_DIR`); defaults to
    /// `build/repos/<repo>/bottlerocket-<version>-<build-id>`.
    #[arg(long)]
    pub outdir: Option<PathBuf>,
}

#[derive(clap::Args, Debug)]
pub struct RepoValidate {
    /// The variant (`BUILDSYS_VARIANT`).
    #[arg(long)]
    pub variant: String,
    #[command(flatten)]
    pub role: RepoRole,
    /// Also download and check every target (`REPO_VALIDATE_TARGETS`).
    #[arg(long, default_value_t = true, action = ArgAction::Set, num_args = 0..=1,
          default_missing_value = "true")]
    pub validate_targets: bool,
}

#[derive(clap::Args, Debug)]
pub struct RepoRefresh {
    #[command(flatten)]
    pub name: NameOpts,
    #[command(flatten)]
    pub role: RepoRole,
    #[command(flatten)]
    pub key: RepoKey,
    /// The metadata expiration policy (`PUBLISH_EXPIRATION_POLICY_PATH`).
    #[arg(long)]
    pub repo_expiration_policy_path: Option<PathBuf>,
    /// Refresh even when metadata already expired (`REPO_UNSAFE_REFRESH`).
    #[arg(long)]
    pub unsafe_refresh: bool,
    /// Where to write the metadata (`PUBLISH_REPO_OUTPUT_DIR`).
    #[arg(long)]
    pub outdir: Option<PathBuf>,
}

#[derive(clap::Args, Debug)]
pub struct RepoCheckExpirations {
    /// The variant (`BUILDSYS_VARIANT`).
    #[arg(long)]
    pub variant: String,
    #[command(flatten)]
    pub role: RepoRole,
    /// Report metadata expiring before this (`REPO_METADATA_EXPIRING_WITHIN`).
    #[arg(long, default_value = EXPIRING_WITHIN)]
    pub expiration_limit: String,
}

#[derive(clap::Args, Debug)]
pub struct FetchVariant {
    #[command(flatten)]
    pub name: NameOpts,
    #[command(flatten)]
    pub role: RepoRole,
    /// The variant's manifest; defaults to its `Cargo.toml`, or one written from the model.
    #[arg(long)]
    pub variant_manifest: Option<PathBuf>,
    /// The prefix of the fetched files (`FILENAME_PREFIX`); defaults to the build's full name.
    #[arg(long)]
    pub filename_prefix: Option<String>,
    /// Use the friendly name, without the build id, as the prefix (`fetch-friendly-variant`).
    #[arg(long, conflicts_with = "filename_prefix")]
    pub friendly: bool,
    /// Where to write the images (`BUILDSYS_OUTPUT_DIR`).
    #[arg(long)]
    pub outdir: Option<PathBuf>,
}

#[derive(Subcommand, Debug)]
pub enum AmiCommand {
    /// Register a variant build as AMIs (`ami`).
    Build(AmiBuild),
    /// Make the AMIs public (`ami-public`).
    Public(AmiInput),
    /// Make the AMIs private (`ami-private`).
    Private(AmiInput),
    /// Grant launch permissions (`grant-ami`).
    Grant(AmiModify),
    /// Revoke launch permissions (`revoke-ami`).
    Revoke(AmiModify),
    /// Validate the AMIs (`validate-ami`).
    Validate(AmiValidate),
}

#[derive(clap::Args, Debug)]
pub struct AmiBuild {
    #[command(flatten)]
    pub build: BuildOpts,
    /// The OS disk image, uncompressed; defaults to the build's, decompressed.
    #[arg(long)]
    pub os_image: Option<PathBuf>,
    /// The data disk image, uncompressed; defaults to the build's, if it has one.
    #[arg(long)]
    pub data_image: Option<PathBuf>,
    /// The variant's manifest; defaults to its `Cargo.toml`, or one written from the model.
    #[arg(long)]
    pub variant_manifest: Option<PathBuf>,
    /// UEFI variables for the AMI; defaults to the sbkeys profile's `efi-vars.aws`, if any.
    #[arg(long)]
    pub uefi_data: Option<PathBuf>,
    /// The sbkeys profile under `<project>/sbkeys/` (`BUILDSYS_SBKEYS_PROFILE`).
    #[arg(long, default_value = crate::secrets::DEFAULT_SBKEYS_PROFILE)]
    pub sbkeys_profile: String,
    /// The AMI name (`PUBLISH_AMI_NAME`).
    #[arg(long)]
    pub name: Option<String>,
    /// The AMI description (`PUBLISH_AMI_DESCRIPTION`); defaults to its name.
    #[arg(long)]
    pub description: Option<String>,
    /// The amispec; defaults to the variant's `amispec.toml`, if any.
    #[arg(long)]
    pub amispec_file: Option<PathBuf>,
    /// Where to write the AMI IDs; defaults to the build's `-amis.json`.
    #[arg(long)]
    pub ami_output: Option<PathBuf>,
    /// Don't show progress (`NO_PROGRESS`).
    #[arg(long)]
    pub no_progress: bool,
    /// Comma-separated regions (`PUBLISH_REGIONS`); defaults to Infra.toml's.
    #[arg(long)]
    pub regions: Option<String>,
}

#[derive(clap::Args, Debug)]
pub struct AmiInput {
    #[command(flatten)]
    pub name: NameOpts,
    /// The AMI IDs; defaults to the build's `-amis.json`.
    #[arg(long)]
    pub ami_input: Option<PathBuf>,
    /// Comma-separated regions (`PUBLISH_REGIONS`).
    #[arg(long)]
    pub regions: Option<String>,
}

#[derive(clap::Args, Debug)]
pub struct AmiModify {
    #[command(flatten)]
    pub input: AmiInput,
    /// Comma-separated user IDs (`GRANT_TO_USERS`, `REVOKE_FROM_USERS`).
    #[arg(long)]
    pub user_ids: Option<String>,
    /// Comma-separated group names (`GRANT_TO_GROUPS`, `REVOKE_FROM_GROUPS`).
    #[arg(long)]
    pub group_names: Option<String>,
    /// Comma-separated organization ARNs (`GRANT_TO_ORGS`, `REVOKE_FROM_ORGS`).
    #[arg(long)]
    pub organization_arns: Option<String>,
    /// Comma-separated organizational unit ARNs (`GRANT_TO_ORG_UNITS`, `REVOKE_FROM_ORG_UNITS`).
    #[arg(long)]
    pub organizational_unit_arns: Option<String>,
}

#[derive(clap::Args, Debug)]
pub struct AmiValidate {
    #[command(flatten)]
    pub name: NameOpts,
    /// The expected AMIs; defaults to the build's `-amis.json`.
    #[arg(long)]
    pub expected_amis_path: Option<PathBuf>,
    /// Write the results here (`AMI_VALIDATION_RESULTS_PATH`).
    #[arg(long)]
    pub write_results_path: Option<PathBuf>,
    /// Comma-separated result statuses to write (`AMI_VALIDATION_RESULTS_FILTER`).
    #[arg(long, requires = "write_results_path")]
    pub write_results_filter: Option<String>,
    /// Print the results as JSON.
    #[arg(long)]
    pub json: bool,
}

#[derive(Subcommand, Debug)]
pub enum SsmCommand {
    /// Set the SSM parameters of a build's AMIs (`ssm`).
    Build(SsmBuild),
    /// Copy SSM parameters from one version to another (`promote-ssm`).
    Promote(SsmPromote),
    /// Validate SSM parameters (`validate-ssm`).
    Validate(SsmValidate),
}

#[derive(clap::Args, Debug)]
pub struct SsmBuild {
    #[command(flatten)]
    pub name: NameOpts,
    /// The AMI IDs; defaults to the build's `-amis.json`.
    #[arg(long)]
    pub ami_input: Option<PathBuf>,
    /// The parameter templates (`PUBLISH_SSM_TEMPLATES_PATH`).
    #[arg(long)]
    pub template_path: Option<PathBuf>,
    /// Where to write the parameters; defaults to the build's `-ssm-params.json`.
    #[arg(long)]
    pub ssm_parameter_output: Option<PathBuf>,
    /// Comma-separated regions (`PUBLISH_REGIONS`).
    #[arg(long)]
    pub regions: Option<String>,
    /// Overwrite existing parameters (`ALLOW_CLOBBER`).
    #[arg(long)]
    pub allow_clobber: bool,
    /// Allow private AMIs.
    #[arg(long)]
    pub allow_private_images: bool,
    /// Only show what would change (`PUBLISH_SSM_DRY_RUN`).
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(clap::Args, Debug)]
pub struct SsmPromote {
    #[command(flatten)]
    pub name: NameOpts,
    /// The version to promote (`SSM_SOURCE`); defaults to `<version>-<build-id>`.
    #[arg(long)]
    pub source: Option<String>,
    /// The version or pointer, such as `latest`, to promote to (`SSM_TARGET`).
    #[arg(long)]
    pub target: String,
    /// The parameter templates (`PUBLISH_SSM_TEMPLATES_PATH`).
    #[arg(long)]
    pub template_path: Option<PathBuf>,
    /// Where to write the parameters; defaults to the build's `-ssm-params.json`.
    #[arg(long)]
    pub ssm_parameter_output: Option<PathBuf>,
    /// Comma-separated regions (`PUBLISH_REGIONS`).
    #[arg(long)]
    pub regions: Option<String>,
    /// Only show what would change (`PUBLISH_SSM_DRY_RUN`).
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(clap::Args, Debug)]
pub struct SsmValidate {
    #[command(flatten)]
    pub name: NameOpts,
    /// The expected parameters; defaults to the build's `-ssm-params.json`.
    #[arg(long)]
    pub expected_parameters_path: Option<PathBuf>,
    /// Also report parameters that are not expected.
    #[arg(long)]
    pub check_unexpected: bool,
    /// Write the results here (`SSM_VALIDATION_RESULTS_PATH`).
    #[arg(long)]
    pub write_results_path: Option<PathBuf>,
    /// Comma-separated result statuses to write (`SSM_VALIDATION_RESULTS_FILTER`).
    #[arg(long, requires = "write_results_path")]
    pub write_results_filter: Option<String>,
    /// Print the results as JSON.
    #[arg(long)]
    pub json: bool,
}

#[derive(Subcommand, Debug)]
pub enum OvaCommand {
    /// Upload a build's OVA (`upload-ova`).
    Upload(OvaUpload),
    /// Upload a build's OVA and mark it as a VM template (`vmware-template`).
    Template(OvaUpload),
}

#[derive(clap::Args, Debug)]
pub struct OvaUpload {
    #[command(flatten)]
    pub build: BuildOpts,
    /// The OVA; defaults to the build's.
    #[arg(long)]
    pub ova: Option<PathBuf>,
    /// The import spec template (`VMWARE_IMPORT_SPEC_PATH`).
    #[arg(long)]
    pub spec: Option<PathBuf>,
    /// The VM name (`VMWARE_VM_NAME`).
    #[arg(long)]
    pub name: Option<String>,
    /// Mark the VM as a template (`MARK_OVA_AS_TEMPLATE`).
    #[arg(long)]
    pub mark_as_template: bool,
    /// Comma-separated datacenters (`VMWARE_DATACENTERS`).
    #[arg(long)]
    pub datacenters: Option<String>,
}

#[derive(clap::Args, Debug)]
pub struct KitArgs {
    /// The local kit (`BUILDSYS_KIT`).
    pub kit: String,
    /// The Infra.toml vendor to publish to (`PUBLISH_VENDOR`; pubsys's `--vendor`, which is
    /// pint's global registry override).
    #[arg(long)]
    pub publish_vendor: String,
    /// Push to this repository instead of one named after the kit (`PUBLISH_KIT_REPO`).
    #[arg(long)]
    pub repo: Option<String>,
    /// The kit version, without its `v` (`BUILDSYS_VERSION_IMAGE`); defaults to the project's.
    #[arg(long)]
    pub version: Option<String>,
    /// The build id (`BUILDSYS_VERSION_BUILD`); defaults to the latest commit's.
    #[arg(long)]
    pub build_id: Option<String>,
    /// The directory of the kit's archives; defaults to the build's.
    #[arg(long)]
    pub kit_path: Option<PathBuf>,
    /// Read the kit from twoliter's `build/kits/` instead of edo storage.
    #[arg(long)]
    pub from_legacy_layout: bool,
}

/// pubsys's arguments, as the strings a `Makefile.toml` task passes.
#[derive(Default)]
struct Argv(Vec<OsString>);

impl Argv {
    fn arg(mut self, flag: &str, value: impl Into<OsString>) -> Self {
        self.0.push(format!("--{flag}").into());
        self.0.push(value.into());
        self
    }

    fn path(self, flag: &str, value: &Path) -> Self {
        self.arg(flag, value.as_os_str())
    }

    fn opt(self, flag: &str, value: Option<impl Into<OsString>>) -> Self {
        match value {
            Some(v) => self.arg(flag, v),
            None => self,
        }
    }

    fn flag(mut self, flag: &str, set: bool) -> Self {
        if set {
            self.0.push(format!("--{flag}").into());
        }
        self
    }

    /// Parses the arguments with pubsys's definition of `T`.
    fn parse<T: clap::Args>(self) -> publish::Result<T> {
        let command = T::augment_args(clap::Command::new("pubsys").no_binary_name(true));
        let matches = command
            .try_get_matches_from(self.0)
            .map_err(|e| Error::Args {
                message: e.to_string(),
            })?;
        T::from_arg_matches(&matches).map_err(|e| Error::Args {
            message: e.to_string(),
        })
    }
}

/// Fails unless `path` exists and is not empty, as the tasks' `[ -s ... ]` checks do.
fn require(path: &Path, what: &str, naming: &Naming, run: &str) -> publish::Result<()> {
    let ok = std::fs::metadata(path)
        .map(|m| m.len() > 0)
        .unwrap_or(false);
    ensure!(
        ok,
        MissingSnafu {
            message: format!(
                "{what} doesn't exist for the current version/commit - {} - please run '{run}' \
                 ({})",
                naming.version_full(),
                path.display()
            ),
        }
    );
    Ok(())
}

fn non_empty(path: &Path) -> bool {
    std::fs::metadata(path)
        .map(|m| m.len() > 0)
        .unwrap_or(false)
}

/// The variant manifest pubsys reads: its `Cargo.toml`, or for a v3 variant one written into
/// `staging` from the model.
fn variant_manifest(build: &Build) -> crate::Result<PathBuf> {
    let cargo = build.model.path(&build.variant.dir).join("Cargo.toml");
    if cargo.exists() {
        return Ok(cargo);
    }
    let manifest = toml::Table::from_iter([(
        "package".to_string(),
        toml::Value::Table(toml::Table::from_iter([
            (
                "name".to_string(),
                toml::Value::String(build.variant.name.to_string()),
            ),
            (
                "metadata".to_string(),
                toml::Value::Table(toml::Table::from_iter([(
                    "build-variant".to_string(),
                    toml::Value::try_from(&build.variant.manifest).map_err(|e| {
                        CliError::Serialize {
                            message: e.to_string(),
                        }
                    })?,
                )])),
            ),
        ])),
    )]);
    let path = build.staging.path().join("Cargo.toml");
    let body = toml::to_string(&manifest).map_err(|e| CliError::Serialize {
        message: e.to_string(),
    })?;
    std::fs::write(&path, body).map_err(|source| Error::Io {
        path: path.clone(),
        source,
    })?;
    Ok(path)
}

/// Decompresses the lz4 image `src` to `dest`, as the `ami` task's `lz4 -df`.
pub(super) async fn decompress(src: &Path, dest: &Path) -> publish::Result<()> {
    let io = |path: &Path| {
        let path = path.to_path_buf();
        move |source| Error::Io { path, source }
    };
    let file = tokio::fs::File::open(src).await.map_err(io(src))?;
    let mut reader = edo::util::Reader::with_decompression(
        tokio::io::BufReader::new(file),
        &edo::storage::Compression::Lz4,
    );
    let mut out = tokio::fs::File::create(dest).await.map_err(io(dest))?;
    tokio::io::copy(&mut reader, &mut out)
        .await
        .map_err(io(src))?;
    Ok(())
}

fn infra_config(args: &Publish, model: &ProjectModel) -> PathBuf {
    args.infra_config_path
        .clone()
        .unwrap_or_else(|| model.root.join(INFRA_TOML))
}

/// `PUBLISH_REPO_OUTPUT_DIR`
fn repo_outdir(model: &ProjectModel, repo: &str, naming: &Naming) -> PathBuf {
    artifacts::build_dir(&model.root)
        .join("repos")
        .join(repo)
        .join(naming.name_version())
}

/// Links `latest` next to `outdir` at it, as the `repo` task's `ln -sfn`.
fn link_latest(outdir: &Path) -> publish::Result<()> {
    let (Some(parent), Some(name)) = (outdir.parent(), outdir.file_name()) else {
        return Ok(());
    };
    let latest = parent.join("latest");
    let _ = std::fs::remove_file(&latest);
    std::os::unix::fs::symlink(name, &latest).map_err(|source| Error::Io {
        path: latest,
        source,
    })
}

/// Links `link` at the file `target` beside it, as `ln -snf`.
fn link_beside(target: &Path, link: &Path) -> publish::Result<()> {
    let Some(name) = target.file_name() else {
        return Ok(());
    };
    let _ = std::fs::remove_file(link);
    std::os::unix::fs::symlink(name, link).map_err(|source| Error::Io {
        path: link.to_path_buf(),
        source,
    })
}

fn create_dir(dir: &Path) -> publish::Result<()> {
    std::fs::create_dir_all(dir).map_err(|source| Error::Io {
        path: dir.to_path_buf(),
        source,
    })
}

/// The arch of `args`, as `pint build` picks it.
fn arch(args: &Args, model: &ProjectModel) -> crate::Result<String> {
    let vars = super::variables(args, Vec::new(), &model.root);
    Ok(crate::transform::target_arch(&vars)
        .map_err(|e| CliError::Arch {
            message: e.to_string(),
        })?
        .to_string())
}

/// A variant build whose files are not read, only named.
async fn named(args: &Args, name: &NameOpts) -> crate::Result<Build> {
    artifacts::variant(args, &BuildOpts::from(name), false).await
}

pub(super) async fn run(args: &Args, publish: &Publish) -> crate::Result<()> {
    match &publish.command {
        PublishCommand::SetupTuf(s) => {
            let model = artifacts::load(args)?;
            super::context::init_logging(args, &model).await?;
            let setup = pubsys_setup::SetupArgs {
                repo: s.role.repo.clone(),
                root_role_path: s.role.root_role(&model.root),
                default_key_path: s.key.key(&model.root, &s.role.repo),
                allow_missing_key: s.without_key,
            };
            pubsys_setup::setup(&infra_config(publish, &model), &setup)
                .await
                .context(publish::SetupSnafu)?;
        }
        PublishCommand::Repo(command) => repo(args, publish, command).await?,
        PublishCommand::Ami(command) => ami(args, publish, command).await?,
        PublishCommand::Ssm(command) => ssm(args, publish, command).await?,
        PublishCommand::Ova(command) => ova(args, publish, command).await?,
        PublishCommand::Kit(k) => kit(args, publish, k).await?,
    }
    Ok(())
}

async fn repo(args: &Args, publish: &Publish, command: &RepoCommand) -> crate::Result<()> {
    match command {
        RepoCommand::Build(r) => {
            // The repo links its targets rather than copying them, so they must outlive the
            // staging directory.
            let build = artifacts::variant_exported(args, &r.build).await?;
            let (model, files, naming) = (&build.model, &build.inputs, &build.inputs.naming);
            let root = &model.root;
            let uki = matches!(
                build.variant.manifest.image_format,
                Some(buildsys::manifest::ImageFormat::Uki)
            );
            let boot_image = match (&r.boot_image, uki) {
                (Some(path), _) => Some(path.clone()),
                (None, true) => None,
                (None, false) => {
                    let path = files.boot_image();
                    require(&path, "Boot image", naming, "pint build")?;
                    Some(path)
                }
            };
            let root_image = r.root_image.clone().unwrap_or_else(|| files.root_image());
            let hash_image = r.hash_image.clone().unwrap_or_else(|| files.hash_image());
            if r.root_image.is_none() || r.hash_image.is_none() {
                require(&root_image, "Image files", naming, "pint build")?;
                require(&hash_image, "Image files", naming, "pint build")?;
            }

            let mut copy_targets = r.copy_targets.clone();
            if copy_targets.is_empty() && !files.no_migrations().exists() {
                let dir = build.staging.path().join("migrations");
                create_dir(&dir)?;
                let tar = files.migrations();
                let file = std::fs::File::open(&tar).map_err(|source| Error::Io {
                    path: tar.clone(),
                    source,
                })?;
                tar::Archive::new(file)
                    .unpack(&dir)
                    .map_err(|source| Error::Io {
                        path: tar.clone(),
                        source,
                    })?;
                let mut migrations: Vec<PathBuf> = std::fs::read_dir(&dir)
                    .map_err(|source| Error::Io {
                        path: dir.clone(),
                        source,
                    })?
                    .filter_map(|e| e.ok().map(|e| e.path()))
                    .collect();
                // The shell glob's order.
                migrations.sort();
                copy_targets = migrations;
            }

            let mut link_targets = r.link_targets.clone();
            if link_targets.is_empty() {
                if !files.no_kmod_kit().exists() {
                    link_targets.push(files.kmod_kit());
                }
                if non_empty(&files.os_disk()) {
                    link_targets.push(files.os_disk());
                    link_targets.push(files.os_disk_friendly());
                }
                if non_empty(&files.data_disk()) {
                    link_targets.push(files.data_disk());
                    link_targets.push(files.data_disk_friendly());
                }
                if non_empty(&model.path(&build.variant.dir).join("template.ovf")) {
                    let ova = files.repo_ova();
                    ensure!(
                        non_empty(&ova),
                        MissingSnafu {
                            message: format!(
                                "An OVA doesn't exist for the current version/commit - {}. An \
                                 OVA is required to build a repo",
                                naming.version_full()
                            ),
                        }
                    );
                    link_targets.push(ova);
                }
            }

            let wave_policy = match &r.wave_policy_path {
                Some(path) => path.clone(),
                None => {
                    let path = build.staging.path().join("default-waves.toml");
                    std::fs::write(&path, build_scripts::WAVES_DEFAULT.body).map_err(|source| {
                        Error::Io {
                            path: path.clone(),
                            source,
                        }
                    })?;
                    path
                }
            };
            let outdir =
                (r.outdir.clone()).unwrap_or_else(|| repo_outdir(model, &r.role.repo, naming));

            let mut argv = Argv::default()
                .arg("repo", &r.role.repo)
                .arg("arch", &naming.arch)
                .arg("version", &naming.version)
                .arg("variant", &naming.variant);
            if let Some(boot) = &boot_image {
                argv = argv.path("boot-image", boot);
            }
            argv = argv
                .path("root-image", &root_image)
                .path("hash-image", &hash_image);
            for target in &link_targets {
                argv = argv.path("link-target", target);
            }
            for target in &copy_targets {
                argv = argv.path("copy-target", target);
            }
            let policy = (r.repo_expiration_policy_path.clone())
                .unwrap_or_else(|| root.join(EXPIRATION_POLICY));
            let release =
                (r.release_config_path.clone()).unwrap_or_else(|| root.join(RELEASE_TOML));
            let repo_args: pubsys::repo::RepoArgs = argv
                .path("repo-expiration-policy-path", &policy)
                .path("release-config-path", &release)
                .path("wave-policy-path", &wave_policy)
                .opt("release-start-time", r.release_start_time.as_deref())
                .path("root-role-path", &r.role.root_role(root))
                .path("default-key-path", &r.key.key(root, &r.role.repo))
                .path("outdir", &outdir)
                .parse()?;
            pubsys::build_repo(&infra_config(publish, model), &repo_args)
                .await
                .context(PubsysSnafu)?;
            link_latest(&outdir)?;
        }
        RepoCommand::Validate(v) => {
            let model = artifacts::load(args)?;
            super::context::init_logging(args, &model).await?;
            let repo_args: pubsys::repo::validate_repo::ValidateRepoArgs = Argv::default()
                .arg("repo", &v.role.repo)
                .arg("arch", arch(args, &model)?)
                .arg("variant", &v.variant)
                .path("root-role-path", &v.role.root_role(&model.root))
                .flag("validate-targets", v.validate_targets)
                .parse()?;
            pubsys::validate_repo(&infra_config(publish, &model), &repo_args)
                .await
                .context(PubsysSnafu)?;
        }
        RepoCommand::CheckExpirations(c) => {
            let model = artifacts::load(args)?;
            super::context::init_logging(args, &model).await?;
            let check: pubsys::repo::check_expirations::CheckExpirationsArgs = Argv::default()
                .arg("repo", &c.role.repo)
                .arg("arch", arch(args, &model)?)
                .arg("variant", &c.variant)
                .path("root-role-path", &c.role.root_role(&model.root))
                .arg("expiration-limit", &c.expiration_limit)
                .parse()?;
            pubsys::check_repo_expirations(&infra_config(publish, &model), &check)
                .await
                .context(PubsysSnafu)?;
        }
        RepoCommand::Refresh(r) => {
            let build = named(args, &r.name).await?;
            let (model, naming) = (&build.model, &build.outputs.naming);
            let root = &model.root;
            let policy = (r.repo_expiration_policy_path.clone())
                .unwrap_or_else(|| root.join(EXPIRATION_POLICY));
            let outdir =
                (r.outdir.clone()).unwrap_or_else(|| repo_outdir(model, &r.role.repo, naming));
            let refresh: pubsys::repo::refresh_repo::RefreshRepoArgs = Argv::default()
                .arg("repo", &r.role.repo)
                .arg("arch", &naming.arch)
                .arg("variant", &naming.variant)
                .path("root-role-path", &r.role.root_role(root))
                .path("default-key-path", &r.key.key(root, &r.role.repo))
                .path("repo-expiration-policy-path", &policy)
                .flag("unsafe-refresh", r.unsafe_refresh)
                .path("outdir", &outdir)
                .parse()?;
            pubsys::refresh_repo(&infra_config(publish, model), &refresh)
                .await
                .context(PubsysSnafu)?;
        }
        RepoCommand::FetchVariant(f) => {
            let build = named(args, &f.name).await?;
            let (model, naming) = (&build.model, &build.outputs.naming);
            let prefix = match (&f.filename_prefix, f.friendly) {
                (Some(prefix), _) => prefix.clone(),
                (None, true) => naming.name_friendly(),
                (None, false) => naming.name_full(),
            };
            let outdir =
                (f.outdir.clone()).unwrap_or_else(|| build.outputs.output_dir().to_path_buf());
            create_dir(&build.outputs.dir)?;
            let manifest = match &f.variant_manifest {
                Some(path) => path.clone(),
                None => variant_manifest(&build)?,
            };
            let fetch: pubsys::repo::fetch_variant::FetchVariantArgs = Argv::default()
                .arg("repo", &f.role.repo)
                .arg("arch", &naming.arch)
                .arg("variant", &naming.variant)
                .arg("version", &naming.version)
                .arg("build", &naming.build_id)
                .path("variant-manifest", &manifest)
                .arg("filename-prefix", prefix)
                .path("root-role-path", &f.role.root_role(&model.root))
                .path("outdir", &outdir)
                .parse()?;
            pubsys::fetch_variant(&infra_config(publish, model), &fetch)
                .await
                .context(PubsysSnafu)?;
        }
    }
    Ok(())
}

async fn ami(args: &Args, publish: &Publish, command: &AmiCommand) -> crate::Result<()> {
    match command {
        AmiCommand::Build(a) => {
            let build = artifacts::variant(args, &a.build, true).await?;
            let (model, files, naming) = (&build.model, &build.inputs, &build.inputs.naming);
            let root = &model.root;
            let os_image = match &a.os_image {
                Some(path) => path.clone(),
                None => {
                    let lz4 = files.os_disk();
                    require(&lz4, "Image file", naming, "pint build")?;
                    let image = build
                        .staging
                        .path()
                        .join(format!("{}.img", naming.name_full()));
                    decompress(&lz4, &image).await?;
                    image
                }
            };
            let data_image = match &a.data_image {
                Some(path) => Some(path.clone()),
                None if non_empty(&files.data_disk()) => {
                    let image =
                        (build.staging.path()).join(format!("{}-data.img", naming.name_full()));
                    decompress(&files.data_disk(), &image).await?;
                    Some(image)
                }
                None => None,
            };
            let manifest = match &a.variant_manifest {
                Some(path) => path.clone(),
                None => variant_manifest(&build)?,
            };
            let uefi_data = a.uefi_data.clone().or_else(|| {
                let path = root
                    .join("sbkeys")
                    .join(&a.sbkeys_profile)
                    .join("efi-vars.aws");
                non_empty(&path).then_some(path)
            });
            let amispec = a.amispec_file.clone().or_else(|| {
                let path = model.path(&build.variant.dir).join("amispec.toml");
                non_empty(&path).then_some(path)
            });
            let output = a.ami_output.clone().unwrap_or_else(|| build.outputs.amis());
            if a.ami_output.is_none() {
                create_dir(&build.outputs.dir)?;
            }
            let name = a.name.clone().unwrap_or_else(|| {
                format!(
                    "{}-{}-{}-v{}-{}",
                    artifacts::IMAGE_NAME,
                    naming.variant,
                    naming.arch,
                    naming.version,
                    naming.build_id
                )
            });
            let ami_args: pubsys::aws::ami::AmiArgs = Argv::default()
                .path("os-image", &os_image)
                .opt("data-image", data_image.as_deref().map(Path::as_os_str))
                .path("variant-manifest", &manifest)
                .opt("uefi-data", uefi_data.as_deref().map(Path::as_os_str))
                .arg("arch", &naming.arch)
                .arg("name", &name)
                .arg("description", a.description.clone().unwrap_or(name.clone()))
                .opt("amispec-file", amispec.as_deref().map(Path::as_os_str))
                .path("ami-output", &output)
                .flag("no-progress", a.no_progress)
                .opt("regions", a.regions.as_deref())
                .parse()?;
            pubsys::build_ami(&infra_config(publish, model), &ami_args)
                .await
                .context(PubsysSnafu)?;
            if a.ami_output.is_none() {
                link_beside(&output, &build.outputs.amis_latest())?;
            }
        }
        AmiCommand::Public(i) => {
            publish_ami(args, publish, i, true, &[("group-names", "all")]).await?
        }
        AmiCommand::Private(i) => {
            publish_ami(args, publish, i, false, &[("group-names", "all")]).await?
        }
        AmiCommand::Grant(m) | AmiCommand::Revoke(m) => {
            let grant = matches!(command, AmiCommand::Grant(_));
            let who: Vec<(&str, &str)> = [
                ("user-ids", &m.user_ids),
                ("group-names", &m.group_names),
                ("organization-arns", &m.organization_arns),
                ("organizational-unit-arns", &m.organizational_unit_arns),
            ]
            .into_iter()
            .filter_map(|(flag, v)| v.as_deref().map(|v| (flag, v)))
            .collect();
            ensure!(
                !who.is_empty(),
                MissingSnafu {
                    message: "--user-ids, --group-names, --organization-arns, and/or \
                              --organizational-unit-arns is mandatory; please give a \
                              comma-separated list of user IDs, group names, organizations, or \
                              organizational units"
                        .to_string(),
                }
            );
            publish_ami(args, publish, &m.input, grant, &who).await?;
        }
        AmiCommand::Validate(v) => {
            let build = named(args, &v.name).await?;
            let path = (v.expected_amis_path.clone()).unwrap_or_else(|| build.outputs.amis());
            require(
                &path,
                "AMI input file",
                &build.outputs.naming,
                "pint publish ami build",
            )?;
            let validate: pubsys::aws::validate_ami::ValidateAmiArgs = Argv::default()
                .path("expected-amis-path", &path)
                .opt(
                    "write-results-path",
                    v.write_results_path.as_deref().map(Path::as_os_str),
                )
                .opt("write-results-filter", v.write_results_filter.as_deref())
                .flag("json", v.json)
                .parse()?;
            pubsys::validate_ami(&infra_config(publish, &build.model), &validate)
                .await
                .context(PubsysSnafu)?;
        }
    }
    Ok(())
}

async fn publish_ami(
    args: &Args,
    publish: &Publish,
    input: &AmiInput,
    grant: bool,
    who: &[(&str, &str)],
) -> crate::Result<()> {
    let build = named(args, &input.name).await?;
    let path = (input.ami_input.clone()).unwrap_or_else(|| build.outputs.amis());
    require(
        &path,
        "AMI input file",
        &build.outputs.naming,
        "pint publish ami build",
    )?;
    let mut argv = Argv::default().flag("grant", grant).flag("revoke", !grant);
    for (flag, value) in who {
        argv = argv.arg(flag, *value);
    }
    let who: pubsys::aws::publish_ami::Who = argv
        .path("ami-input", &path)
        .opt("regions", input.regions.as_deref())
        .parse()?;
    pubsys::publish_ami(&infra_config(publish, &build.model), &who)
        .await
        .context(PubsysSnafu)?;
    Ok(())
}

async fn ssm(args: &Args, publish: &Publish, command: &SsmCommand) -> crate::Result<()> {
    match command {
        SsmCommand::Build(s) => {
            let build = named(args, &s.name).await?;
            let (model, naming) = (&build.model, &build.outputs.naming);
            let input = s.ami_input.clone().unwrap_or_else(|| build.outputs.amis());
            require(&input, "AMI input file", naming, "pint publish ami build")?;
            let templates =
                (s.template_path.clone()).unwrap_or_else(|| model.root.join(SSM_TEMPLATES));
            let output =
                (s.ssm_parameter_output.clone()).unwrap_or_else(|| build.outputs.ssm_params());
            if s.ssm_parameter_output.is_none() {
                create_dir(&build.outputs.dir)?;
            }
            let ssm_args: pubsys::aws::ssm::SsmArgs = Argv::default()
                .path("ami-input", &input)
                .arg("arch", &naming.arch)
                .arg("variant", &naming.variant)
                .arg("version", naming.version_full())
                .path("template-path", &templates)
                .path("ssm-parameter-output", &output)
                .opt("regions", s.regions.as_deref())
                .flag("allow-clobber", s.allow_clobber)
                .flag("allow-private-images", s.allow_private_images)
                .flag("dry-run", s.dry_run)
                .parse()?;
            pubsys::build_ssm(&infra_config(publish, model), &ssm_args)
                .await
                .context(PubsysSnafu)?;
        }
        SsmCommand::Promote(p) => {
            let build = named(args, &p.name).await?;
            let (model, naming) = (&build.model, &build.outputs.naming);
            let templates =
                (p.template_path.clone()).unwrap_or_else(|| model.root.join(SSM_TEMPLATES));
            let output =
                (p.ssm_parameter_output.clone()).unwrap_or_else(|| build.outputs.ssm_params());
            create_dir(&build.outputs.dir)?;
            let promote: pubsys::aws::promote_ssm::PromoteArgs = Argv::default()
                .arg("arch", &naming.arch)
                .arg("variant", &naming.variant)
                .arg(
                    "source",
                    p.source.clone().unwrap_or_else(|| naming.version_full()),
                )
                .arg("target", &p.target)
                .path("template-path", &templates)
                .path("ssm-parameter-output", &output)
                .opt("regions", p.regions.as_deref())
                .flag("dry-run", p.dry_run)
                .parse()?;
            pubsys::promote_ssm(&infra_config(publish, model), &promote)
                .await
                .context(PubsysSnafu)?;
        }
        SsmCommand::Validate(v) => {
            let build = named(args, &v.name).await?;
            let path =
                (v.expected_parameters_path.clone()).unwrap_or_else(|| build.outputs.ssm_params());
            require(
                &path,
                "SSM parameters file",
                &build.outputs.naming,
                "pint publish ssm build",
            )?;
            let validate: pubsys::aws::validate_ssm::ValidateSsmArgs = Argv::default()
                .path("expected-parameters-path", &path)
                .flag("check-unexpected", v.check_unexpected)
                .opt(
                    "write-results-path",
                    v.write_results_path.as_deref().map(Path::as_os_str),
                )
                .opt("write-results-filter", v.write_results_filter.as_deref())
                .flag("json", v.json)
                .parse()?;
            pubsys::validate_ssm(&infra_config(publish, &build.model), &validate)
                .await
                .context(PubsysSnafu)?;
        }
    }
    Ok(())
}

async fn ova(args: &Args, publish: &Publish, command: &OvaCommand) -> crate::Result<()> {
    let (OvaCommand::Upload(o) | OvaCommand::Template(o)) = command;
    let template = o.mark_as_template || matches!(command, OvaCommand::Template(_));
    let build = artifacts::variant(args, &o.build, true).await?;
    let (model, naming) = (&build.model, &build.inputs.naming);
    let ova = o.ova.clone().unwrap_or_else(|| build.inputs.ova());
    if o.ova.is_none() {
        require(&ova, "An OVA", naming, "pint build")?;
    }
    let name = o.name.clone().unwrap_or_else(|| {
        format!(
            "{}-{}-{}-v{}-{}",
            artifacts::IMAGE_NAME,
            naming.variant,
            naming.arch,
            naming.version,
            naming.build_id
        )
    });
    let spec = (o.spec.clone()).unwrap_or_else(|| model.root.join(VMWARE_IMPORT_SPEC));
    let upload: pubsys::vmware::upload_ova::UploadArgs = Argv::default()
        .path("ova", &ova)
        .path("spec", &spec)
        .arg("name", name)
        .flag("mark-as-template", template)
        .opt("datacenters", o.datacenters.as_deref())
        .parse()?;
    pubsys::upload_ova(&infra_config(publish, model), &upload)
        .await
        .context(PubsysSnafu)?;
    Ok(())
}

async fn kit(args: &Args, publish: &Publish, k: &KitArgs) -> crate::Result<()> {
    let model = artifacts::load(args)?;
    let infra = infra_config(publish, &model);
    let config = pubsys_config::InfraConfig::from_path_or_lock(&infra, false)
        .context(InfraConfigSnafu { path: &infra })?;
    let vendor = (config.vendor.as_ref())
        .and_then(|vendors| vendors.get(&k.publish_vendor))
        .ok_or_else(|| Error::Missing {
            message: format!(
                "vendor `{}` is not in {}",
                k.publish_vendor,
                infra.display()
            ),
        })?;
    let opts = BuildOpts {
        variant: String::new(),
        version: k.version.clone(),
        build_id: k.build_id.clone(),
        from_legacy_layout: k.from_legacy_layout,
    };
    let vars = super::variables(
        args,
        (k.build_id.iter())
            .map(|id| (crate::transform::ARG_BUILD_ID.to_string(), id.clone()))
            .collect(),
        &model.root,
    );
    let (build_id, _) = crate::transform::build_id(&vars);
    let version = format!(
        "v{}",
        k.version
            .clone()
            .unwrap_or_else(|| model.release_version.clone())
    );
    let name: crate::model::KitName = k.kit.as_str().into();
    // Kit archives copied out of storage go here; removed when the push is done.
    let mut _staging = None;
    let kit_dir = match &k.kit_path {
        Some(path) => {
            super::context::init_logging(args, &model).await?;
            path.clone()
        }
        None => {
            let staging = artifacts::staging(&model)?;
            let dir = artifacts::kit(
                args,
                &model,
                &name,
                &opts,
                &publish::kit::ARCHES,
                staging.path(),
            )
            .await?;
            _staging = Some(staging);
            dir
        }
    };

    let kit_name = kit_dir
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| k.kit.clone());
    let push = publish::kit::KitPush {
        registry: vendor.registry.clone(),
        repository: k.repo.clone().unwrap_or_else(|| kit_name.clone()),
        version,
        build_id,
    };
    publish::kit::publish(&kit_dir, &kit_name, &push).await?;
    Ok(())
}

#[cfg(test)]
mod test {
    use super::*;
    use clap::CommandFactory;
    use std::collections::BTreeSet;

    fn options(command: &clap::Command) -> BTreeSet<String> {
        command
            .get_arguments()
            .filter_map(|a| a.get_long().map(str::to_string))
            .filter(|name| name != "help")
            .collect()
    }

    fn pint(path: &[&str]) -> BTreeSet<String> {
        let mut command = super::super::Args::command();
        command.build();
        let mut command = &command;
        for name in path {
            command = command
                .find_subcommand(name)
                .unwrap_or_else(|| panic!("no subcommand {name}"));
        }
        options(command)
    }

    fn pubsys<T: clap::Args>() -> BTreeSet<String> {
        options(&T::augment_args(clap::Command::new("pubsys")))
    }

    /// Every pubsys option is a pint option of the same name, except those pint names
    /// differently or fills in itself.
    #[track_caller]
    fn same_names<T: clap::Args>(path: &[&str], filled: &[&str]) {
        let pint = pint(path);
        let missing: Vec<String> = pubsys::<T>()
            .into_iter()
            .filter(|name| !pint.contains(name) && !filled.contains(&name.as_str()))
            .collect();
        assert!(
            missing.is_empty(),
            "pint publish {} lacks pubsys options {missing:?}",
            path[1..].join(" ")
        );
    }

    #[test]
    fn options_are_named_as_in_pubsys() {
        // `--arch` is pint's global option.
        same_names::<pubsys::repo::RepoArgs>(&["publish", "repo", "build"], &[]);
        same_names::<pubsys::repo::validate_repo::ValidateRepoArgs>(
            &["publish", "repo", "validate"],
            &[],
        );
        same_names::<pubsys::repo::refresh_repo::RefreshRepoArgs>(
            &["publish", "repo", "refresh"],
            &[],
        );
        same_names::<pubsys::repo::check_expirations::CheckExpirationsArgs>(
            &["publish", "repo", "check-expirations"],
            &[],
        );
        // `--build` is `--build-id`, as in the other commands.
        same_names::<pubsys::repo::fetch_variant::FetchVariantArgs>(
            &["publish", "repo", "fetch-variant"],
            &["build"],
        );
        same_names::<pubsys::aws::ami::AmiArgs>(&["publish", "ami", "build"], &[]);
        // The subcommand is `--grant` or `--revoke`.
        for (command, who) in [("public", false), ("private", false), ("grant", true)] {
            let filled: &[&str] = if who {
                &["grant", "revoke"]
            } else {
                &[
                    "grant",
                    "revoke",
                    "user-ids",
                    "group-names",
                    "organization-arns",
                    "organizational-unit-arns",
                ]
            };
            same_names::<pubsys::aws::publish_ami::Who>(&["publish", "ami", command], filled);
        }
        same_names::<pubsys::aws::validate_ami::ValidateAmiArgs>(
            &["publish", "ami", "validate"],
            &[],
        );
        same_names::<pubsys::aws::ssm::SsmArgs>(&["publish", "ssm", "build"], &[]);
        same_names::<pubsys::aws::promote_ssm::PromoteArgs>(&["publish", "ssm", "promote"], &[]);
        same_names::<pubsys::aws::validate_ssm::ValidateSsmArgs>(
            &["publish", "ssm", "validate"],
            &[],
        );
        same_names::<pubsys::vmware::upload_ova::UploadArgs>(&["publish", "ova", "upload"], &[]);
        // `--vendor` is `--publish-vendor`: pint's `--vendor` is its global registry override.
        same_names::<pubsys::kit::publish_kit::PublishKitArgs>(&["publish", "kit"], &["vendor"]);
        same_names::<pubsys_setup::SetupArgs>(&["publish", "setup-tuf"], &["allow-missing-key"]);
    }

    #[test]
    fn parses_publish_commands() {
        for argv in [
            &["publish", "setup-tuf", "--without-key"][..],
            &["publish", "repo", "build", "--variant", "aws-dev"],
            &[
                "publish",
                "repo",
                "validate",
                "--variant",
                "aws-dev",
                "--validate-targets",
                "false",
            ],
            &[
                "publish",
                "repo",
                "refresh",
                "--variant",
                "aws-dev",
                "--unsafe-refresh",
            ],
            &[
                "publish",
                "repo",
                "check-expirations",
                "--variant",
                "aws-dev",
            ],
            &[
                "publish",
                "repo",
                "fetch-variant",
                "--variant",
                "aws-dev",
                "--friendly",
            ],
            &[
                "publish",
                "ami",
                "build",
                "--variant",
                "aws-dev",
                "--from-legacy-layout",
            ],
            &["publish", "ami", "public", "--variant", "aws-dev"],
            &[
                "publish",
                "ami",
                "grant",
                "--variant",
                "aws-dev",
                "--user-ids",
                "1,2",
            ],
            &[
                "publish",
                "ami",
                "validate",
                "--variant",
                "aws-dev",
                "--json",
            ],
            &[
                "publish",
                "ssm",
                "build",
                "--variant",
                "aws-dev",
                "--dry-run",
            ],
            &[
                "publish",
                "ssm",
                "promote",
                "--variant",
                "aws-dev",
                "--target",
                "latest",
            ],
            &["publish", "ssm", "validate", "--variant", "aws-dev"],
            &["publish", "ova", "upload", "--variant", "vmware-dev"],
            &["publish", "ova", "template", "--variant", "vmware-dev"],
            &[
                "publish",
                "--infra-config",
                "I.toml",
                "kit",
                "core-kit",
                "--publish-vendor",
                "br",
            ],
        ] {
            let parsed = super::super::Args::try_parse_from(
                std::iter::once("pint").chain(argv.iter().copied()),
            );
            assert!(parsed.is_ok(), "{argv:?}: {}", parsed.unwrap_err());
        }
        assert!(
            super::super::Args::try_parse_from([
                "pint",
                "publish",
                "ssm",
                "promote",
                "--variant",
                "v"
            ])
            .is_err(),
            "--target is required"
        );
    }

    /// The pubsys arguments parse with pubsys's own definitions.
    #[test]
    fn builds_pubsys_arguments() {
        let repo: pubsys::repo::validate_repo::ValidateRepoArgs = Argv::default()
            .arg("repo", "default")
            .arg("arch", "x86_64")
            .arg("variant", "aws-dev")
            .arg("root-role-path", "/r.json")
            .flag("validate-targets", true)
            .parse()
            .unwrap();
        assert!(repo.validate_targets);
        assert_eq!(repo.root_role_path, PathBuf::from("/r.json"));
        let err = Argv::default()
            .arg("repo", "x")
            .parse::<pubsys::repo::RepoArgs>();
        assert!(err.is_err());
    }

    #[test]
    fn derives_repo_outdir_like_makefile() {
        let (_dir, root) = crate::test_util::project_copy("local-kit");
        let model = crate::load::load(&root, &Default::default()).unwrap().model;
        let naming = Naming {
            variant: "hello-ootb".into(),
            arch: "x86_64".into(),
            version: "1.0.0".into(),
            build_id: "abcdef12".into(),
        };
        assert_eq!(
            repo_outdir(&model, "default", &naming),
            root.join("build/repos/default/bottlerocket-1.0.0-abcdef12")
        );
    }
}
