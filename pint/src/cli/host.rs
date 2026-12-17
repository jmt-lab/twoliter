//! Host commands that are not publishing (docs/pint/10): PCR prediction, reproducibility checks,
//! advisory checks, and pruning storage. Each is a library call.

use super::artifacts::{self, BuildOpts};
use super::context::{create_context, init_logging, schema};
use super::{Args, Error};
use crate::load::legacy::makefile;
use edo::context::LockMode;
use std::path::{Path, PathBuf};

#[derive(clap::Args, Debug)]
pub struct PredictPcrs {
    /// Predict for this AMI, which must be in your account (`twoliter predict-pcrs`).
    #[arg(long, required_unless_present = "variant", conflicts_with = "variant")]
    pub ami_id: Option<String>,
    /// The AWS region of the AMI.
    #[arg(long, env = "AWS_REGION")]
    pub region: Option<String>,
    /// The AWS profile to use.
    #[arg(long)]
    pub profile: Option<String>,
    /// Predict for this variant's build instead, from its disk image (`pcrsys disk`).
    #[arg(long)]
    pub variant: Option<String>,
    /// The build id of the variant's build; defaults to the latest commit's.
    #[arg(long, requires = "variant")]
    pub build_id: Option<String>,
    /// Read the variant's build from twoliter's `build/` layout instead of edo storage.
    #[arg(long, requires = "variant")]
    pub from_legacy_layout: bool,
    /// The Secure Boot variables; defaults to the sbkeys profile's `efi-vars.json`.
    #[arg(long, requires = "variant")]
    pub efi_vars: Option<PathBuf>,
    /// The sbkeys profile under `<project>/sbkeys/` (`BUILDSYS_SBKEYS_PROFILE`).
    #[arg(long, default_value = crate::secrets::DEFAULT_SBKEYS_PROFILE)]
    pub sbkeys_profile: String,
    /// The platform the image boots on. An AMI's is always `aws`.
    #[arg(
        long,
        value_enum,
        default_value_t = pcrsys::platform::Platform::Aws,
        conflicts_with = "ami_id"
    )]
    pub platform: pcrsys::platform::Platform,
}

#[derive(clap::Subcommand, Debug)]
pub enum Repro {
    /// Print the variant, architecture, version and build ID that produced an AMI.
    Resolve {
        #[command(flatten)]
        aws: reprosys::AwsArgs,
    },
    /// Download an AMI's root and data snapshots as raw images.
    Download {
        #[command(flatten)]
        aws: reprosys::AwsArgs,
        /// Directory to write root.img and data.img into.
        #[arg(long)]
        out_dir: PathBuf,
    },
    /// Compare a rebuilt image against a downloaded one; exits 2 when they differ.
    Compare(ReproCompare),
}

#[derive(clap::Args, Debug)]
pub struct ReproCompare {
    /// Image rebuilt from source; defaults to `--variant`'s build.
    #[arg(long, required_unless_present = "variant")]
    pub expected: Option<PathBuf>,
    /// Image downloaded from the AMI.
    #[arg(long)]
    pub actual: PathBuf,
    /// Data image rebuilt from source; defaults to `--variant`'s build's, if it has one.
    #[arg(long)]
    pub expected_data: Option<PathBuf>,
    /// Data image downloaded from the AMI.
    #[arg(long)]
    pub actual_data: Option<PathBuf>,
    /// Also write the JSON report to this file.
    #[arg(long)]
    pub report: Option<PathBuf>,
    /// Write a detailed log of every comparison step to this file, as JSON Lines.
    #[arg(long)]
    pub log: Option<PathBuf>,
    /// The AMI's description, as printed by `resolve`, for the summary and the log.
    #[arg(long)]
    pub ami_info: Option<PathBuf>,
    /// Print a summary of the report instead of the report.
    #[arg(long, requires = "ami_info")]
    pub summary: bool,
    /// List every differing file, full hashes and the notes in the summary.
    #[arg(long)]
    pub verbose: bool,
    /// The source checkout the image was rebuilt from, for the log.
    #[arg(long)]
    pub source_dir: Option<PathBuf>,
    /// Take the rebuilt images from this variant's build.
    #[arg(long)]
    pub variant: Option<String>,
    /// The build id of the variant's build; defaults to the latest commit's.
    #[arg(long, requires = "variant")]
    pub build_id: Option<String>,
    /// Read the variant's build from twoliter's `build/` layout instead of edo storage.
    #[arg(long, requires = "variant")]
    pub from_legacy_layout: bool,
}

#[derive(clap::Args, Debug)]
pub struct CheckAdvisories {
    /// The advisories; defaults to `<project>/advisories`.
    #[arg(long)]
    pub advisories_dir: Option<PathBuf>,
    /// The package specs; defaults to `<project>/packages`.
    #[arg(long)]
    pub packages_dir: Option<PathBuf>,
    /// The package name prefix, `%{_cross_os}`; defaults to `rpm --eval %{_cross_os}`, as
    /// `advisory-checker` does.
    #[arg(long)]
    pub os_prefix: Option<String>,
}

#[derive(clap::Args, Debug)]
pub struct Prune {
    /// Remove every artifact in storage, not only stale ones.
    #[arg(long)]
    pub all: bool,
    /// Also remove what twoliter's `clean` removes from `build/`: packages, kits, external
    /// kits, images, logs, repos, state, tools, and metadata.
    #[arg(long)]
    pub legacy: bool,
    /// Also remove the Go module cache (`purge-go-vendor`).
    #[arg(long)]
    pub go_vendor: bool,
    /// Also remove the build's cargo home (`purge-cargo`).
    #[arg(long)]
    pub cargo: bool,
}

/// The variant build `name` selects, as `BuildOpts`.
fn build_opts(variant: &str, build_id: &Option<String>, from_legacy_layout: bool) -> BuildOpts {
    BuildOpts {
        variant: variant.to_string(),
        version: None,
        build_id: build_id.clone(),
        from_legacy_layout,
    }
}

/// Decompresses the build's `.img.lz4` disk image `lz4` into `staging`, if it exists.
async fn disk_image(lz4: &Path, staging: &Path, name: &str) -> crate::Result<Option<PathBuf>> {
    if !lz4.exists() {
        return Ok(None);
    }
    let image = staging.join(name);
    super::publish::decompress(lz4, &image).await?;
    Ok(Some(image))
}

fn print_json(value: &impl serde::Serialize) -> crate::Result<()> {
    println!("{}", super::to_json(value)?);
    Ok(())
}

fn failed(message: impl std::fmt::Display) -> crate::Error {
    Error::Host {
        message: message.to_string(),
    }
    .into()
}

/// Checks, as `twoliter predict-pcrs` does, that `ami_id` is available and in the caller's
/// account: pcrsys reads its snapshot directly.
async fn check_ami_owner(
    ami_id: &str,
    region: Option<&String>,
    profile: Option<&String>,
) -> crate::Result<()> {
    let config = pcrsys::aws::build_client_config(region, profile).await;
    let identity = aws_sdk_sts::Client::new(&config)
        .get_caller_identity()
        .send()
        .await
        .map_err(|e| {
            failed(format!(
                "Unable to verify AWS credentials (sts:GetCallerIdentity): {}",
                aws_sdk_sts::error::DisplayErrorContext(e)
            ))
        })?;
    let account = identity
        .account()
        .ok_or_else(|| failed("GetCallerIdentity returned no account"))?;
    let images = aws_sdk_ec2::Client::new(&config)
        .describe_images()
        .image_ids(ami_id)
        .send()
        .await
        .map_err(|e| {
            failed(format!(
                "Unable to describe AMI {ami_id}: {}",
                aws_sdk_ec2::error::DisplayErrorContext(e)
            ))
        })?;
    let image = images
        .images()
        .first()
        .ok_or_else(|| failed(format!("AMI {ami_id} not found")))?;
    if image.state() != Some(&aws_sdk_ec2::types::ImageState::Available) {
        return Err(failed(format!("AMI {ami_id} is not available")));
    }
    let owner = image.owner_id().ok_or_else(|| {
        failed(format!(
            "AMI {ami_id} has no owner ID; cannot verify that it is in your account"
        ))
    })?;
    if owner != account {
        return Err(failed(format!(
            "AMI {ami_id} is owned by account {owner}, not {account}; pcrsys can only read \
             AMIs in your account."
        )));
    }
    tracing::info!("AMI {ami_id} is owned by this account, reading it directly");
    Ok(())
}

pub(super) async fn predict_pcrs(args: &Args, p: &PredictPcrs) -> crate::Result<()> {
    let predictions = match (&p.ami_id, &p.variant) {
        (Some(ami_id), _) => {
            let model = artifacts::load(args)?;
            init_logging(args, &model).await?;
            check_ami_owner(ami_id, p.region.as_ref(), p.profile.as_ref()).await?;
            pcrsys::predict_ami(ami_id, p.region.as_ref(), p.profile.as_ref())
                .await
                .map_err(|e| failed(snafu::Report::from_error(e)))?
        }
        (None, Some(variant)) => {
            let opts = build_opts(variant, &p.build_id, p.from_legacy_layout);
            let build = artifacts::variant(args, &opts, true).await?;
            let lz4 = build.inputs.os_disk();
            let image = disk_image(&lz4, build.staging.path(), "disk.img")
                .await?
                .ok_or_else(|| {
                    failed(format!("{} has no disk image {}", variant, lz4.display()))
                })?;
            let efi_vars = p.efi_vars.clone().unwrap_or_else(|| {
                (build.model.root)
                    .join("sbkeys")
                    .join(&p.sbkeys_profile)
                    .join("efi-vars.json")
            });
            let platform = p.platform;
            tokio::task::spawn_blocking(move || {
                pcrsys::predict_disk(&image, &efi_vars, platform)
                    .map_err(|e| snafu::Report::from_error(e).to_string())
            })
            .await
            .map_err(failed)?
            .map_err(failed)?
        }
        (None, None) => unreachable!("clap requires --ami-id or --variant"),
    };
    print_json(&predictions)
}

pub(super) async fn repro(args: &Args, r: &Repro) -> crate::Result<()> {
    match r {
        Repro::Resolve { aws } => {
            let model = artifacts::load(args)?;
            init_logging(args, &model).await?;
            let info = reprosys::resolve(aws).await;
            print_json(&info.map_err(|e| failed(snafu::Report::from_error(e)))?)
        }
        Repro::Download { aws, out_dir } => {
            let model = artifacts::load(args)?;
            init_logging(args, &model).await?;
            let output = reprosys::download(aws, out_dir).await;
            print_json(&output.map_err(|e| failed(snafu::Report::from_error(e)))?)
        }
        Repro::Compare(c) => {
            // Holds the rebuilt images taken from a variant's build until the comparison ends.
            let mut _build = None;
            let (mut expected, mut expected_data) = (c.expected.clone(), c.expected_data.clone());
            if let Some(variant) = &c.variant {
                let opts = build_opts(variant, &c.build_id, c.from_legacy_layout);
                let build = artifacts::variant(args, &opts, true).await?;
                let staging = build.staging.path();
                if expected.is_none() {
                    let lz4 = build.inputs.os_disk();
                    expected = Some(disk_image(&lz4, staging, "rebuilt.img").await?.ok_or_else(
                        || failed(format!("{variant} has no disk image {}", lz4.display())),
                    )?);
                }
                if expected_data.is_none() {
                    expected_data =
                        disk_image(&build.inputs.data_disk(), staging, "rebuilt-data.img").await?;
                }
                _build = Some(build);
            } else {
                let model = artifacts::load(args)?;
                init_logging(args, &model).await?;
            }
            let compare = reprosys::CompareArgs {
                expected: expected.expect("clap requires --expected or --variant"),
                actual: c.actual.clone(),
                expected_data,
                actual_data: c.actual_data.clone(),
                report: c.report.clone(),
                log: c.log.clone(),
                ami_info: c.ami_info.clone(),
                summary: c.summary,
                verbose: c.verbose,
                twoliter_version: Some(format!("pint-{}", env!("CARGO_PKG_VERSION"))),
                source_dir: c.source_dir.clone(),
            };
            let verdict = tokio::task::spawn_blocking(move || {
                reprosys::compare(compare).map_err(|e| snafu::Report::from_error(e).to_string())
            })
            .await
            .map_err(failed)?
            .map_err(failed)?;
            match verdict {
                reprosys::Verdict::Verified => Ok(()),
                reprosys::Verdict::Failed => Err(Error::NotVerified.into()),
            }
        }
    }
}

pub(super) fn check_migrations(args: &Args) -> crate::Result<()> {
    use crate::check::migrations::{Outcome, check, report};
    match check(&args.root()?).map_err(failed)? {
        Outcome::Skipped => {
            println!("No Release.toml found, skipping checks for migrations.");
            Ok(())
        }
        Outcome::Checked(problems) if problems.is_empty() => Ok(()),
        Outcome::Checked(problems) => {
            print!("{}", report(&problems));
            Err(failed(format!(
                "found {} problem(s) with data store migrations",
                problems.len()
            )))
        }
    }
}

pub(super) fn check_advisories(args: &Args, c: &CheckAdvisories) -> crate::Result<()> {
    let root = args.root()?;
    let advisories = (c.advisories_dir.clone()).unwrap_or_else(|| root.join("advisories"));
    let packages = (c.packages_dir.clone()).unwrap_or_else(|| root.join("packages"));
    // As `advisory-checker` does.
    if !advisories.is_dir() {
        println!(
            "Advisories directory '{}' not found, skipping advisory check",
            advisories.display()
        );
        return Ok(());
    }
    let os_prefix = match &c.os_prefix {
        Some(prefix) => prefix.clone(),
        None if packages.exists() => {
            advisory_checker::cross_os().map_err(|e| failed(snafu::Report::from_error(e)))?
        }
        None => String::new(),
    };
    advisory_checker::validate_advisories(&advisories, &packages, &os_prefix)
        .map_err(|e| failed(snafu::Report::from_error(e)))?;
    println!("Advisory validation passed for {}", advisories.display());
    Ok(())
}

/// Removes `dir` and everything in it, if it exists.
async fn remove(dir: &Path) -> crate::Result<()> {
    match tokio::fs::remove_dir_all(dir).await {
        Ok(()) => {
            tracing::info!("removed {}", dir.display());
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(failed(format!("failed to remove {}: {e}", dir.display()))),
    }
}

/// Makes everything under `dir` writable by its owner, as `purge-go-vendor`'s `chmod -R 755`:
/// Go writes its module cache read-only.
fn make_writable(dir: &Path) -> crate::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let Ok(meta) = std::fs::symlink_metadata(dir) else {
        return Ok(());
    };
    if !meta.is_dir() {
        return Ok(());
    }
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755))
        .map_err(|e| failed(format!("failed to chmod {}: {e}", dir.display())))?;
    for entry in std::fs::read_dir(dir).map_err(|e| failed(format!("{}: {e}", dir.display())))? {
        let entry = entry.map_err(|e| failed(format!("{}: {e}", dir.display())))?;
        make_writable(&entry.path())?;
    }
    Ok(())
}

/// The `Makefile.toml` directory variable `name` of the project at `root`.
fn makefile_dir(name: &str, root: &Path) -> PathBuf {
    PathBuf::from(
        makefile::env(name, root)
            .unwrap_or_else(|| panic!("Makefile.toml defines {name} statically")),
    )
}

/// The `build/` directories twoliter's `clean` tasks remove.
pub fn legacy_dirs(root: &Path) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = [
        "BUILDSYS_PACKAGES_DIR",
        "BUILDSYS_KITS_DIR",
        "BUILDSYS_EXTERNAL_KITS_DIR",
        "BUILDSYS_IMAGES_DIR",
        "BUILDSYS_LOGS_DIR",
        "BUILDSYS_STATE_DIR",
        "BUILDSYS_METADATA_DIR",
    ]
    .into_iter()
    .map(|name| makefile_dir(name, root))
    .collect();
    let build = artifacts::build_dir(root);
    // `PUBLISH_REPO_BASE_DIR`, and the tools directory twoliter installs for its tasks.
    dirs.extend([build.join("repos"), build.join("tools")]);
    dirs
}

/// Prunes edo storage: for each transform the project lowers to, every stored artifact with its
/// prefix other than the current one (`Storage::prune_local`); everything with `--all`.
/// Artifacts are per arch, so this prunes the `--arch` builds.
pub(super) async fn prune(args: &Args, p: &Prune) -> crate::Result<()> {
    let lowered = schema(args, false, &[])?;
    let root = lowered.model.root.clone();
    let (ctx, _) = create_context(args, "<prune>", Vec::new(), LockMode::Locked).await?;
    let storage = ctx.storage();
    let before = storage.safe_list().await.map_err(failed)?.len();
    if p.all {
        storage.prune_local_all().await.map_err(failed)?;
    } else {
        for addr in lowered.schema.transforms().keys() {
            let Some(transform) = ctx.get_transform(addr) else {
                continue;
            };
            let id = match transform.get_unique_id(&ctx.get_handle()).await {
                Ok(id) => id,
                // A transform whose inputs can't be resolved has no current artifact to keep.
                Err(e) => {
                    tracing::debug!("not pruning {addr}: {e}");
                    continue;
                }
            };
            storage
                .prune_local(&id)
                .await
                .map_err(Box::new)
                .map_err(|e| failed(format!("failed to prune {addr}: {e}")))?;
        }
    }
    let after = storage.safe_list().await.map_err(failed)?.len();
    tracing::info!(
        "pruned {} artifacts; {after} remain",
        before.saturating_sub(after)
    );
    if p.legacy {
        for dir in legacy_dirs(&root) {
            remove(&dir).await?;
        }
    }
    if p.go_vendor {
        let cache = makefile_dir("GO_MOD_CACHE", &root);
        make_writable(&cache)?;
        remove(&cache).await?;
    }
    if p.cargo {
        remove(&makefile_dir("CARGO_HOME", &root)).await?;
    }
    Ok(())
}

#[derive(clap::Args, Debug)]
pub struct CheckLicenses {
    /// Pass even when the check fails (`BUILDSYS_ALLOW_FAILED_LICENSE_CHECK`).
    #[arg(long)]
    pub allow_failure: bool,
}

#[derive(clap::Subcommand, Debug)]
pub enum BootConfig {
    /// Apply `bootconfig-input` to `bootconfig.data`, creating it if needed (`boot-config`).
    Create,
    /// List the boot configuration in `bootconfig.data` (`validate-boot-config`).
    Validate,
}

#[derive(clap::Subcommand, Debug)]
pub enum Sbkeys {
    /// Check the Secure Boot signing profile, and generate local keys when there is none
    /// (`build-sbkeys`).
    Generate(SbkeysGenerate),
}

#[derive(clap::Args, Debug)]
pub struct SbkeysGenerate {
    /// The profile under `<project>/sbkeys/` (`BUILDSYS_SBKEYS_PROFILE`).
    #[arg(long, default_value = crate::secrets::DEFAULT_SBKEYS_PROFILE)]
    pub profile: String,
    /// The variant whose image format the profile must sign (`BUILDSYS_VARIANT`); defaults to
    /// UKI when every variant of the project boots a UKI.
    #[arg(long)]
    pub variant: Option<String>,
}

/// Builds the transform at `at` and copies its `output/` into `dest`.
async fn run_task(
    args: &Args,
    at: &str,
    extra: Vec<(String, String)>,
    missing: impl FnOnce() -> String,
    dest: &Path,
) -> crate::Result<()> {
    let (ctx, _) = create_context(args, at, extra, LockMode::Locked).await?;
    let addr = super::parse_addr(at)?;
    if ctx.get_transform(&addr).is_none() {
        return Err(failed(missing()));
    }
    ctx.run(&addr)
        .await
        .map_err(Box::new)
        .map_err(|source| Error::Edo { source })?;
    super::export::unpack_stored(&ctx, at, dest).await
}

pub(super) async fn check_licenses(args: &Args, c: &CheckLicenses) -> crate::Result<()> {
    let extra = if c.allow_failure {
        vec![(
            crate::lower::ARG_ALLOW_FAILED_LICENSE_CHECK.to_string(),
            "true".to_string(),
        )]
    } else {
        Vec::new()
    };
    let out = tempfile::tempdir().map_err(failed)?;
    run_task(
        args,
        crate::lower::CHECK_LICENSES,
        extra,
        || "the project has no `sources/` workspace with a Cargo.toml to check".to_string(),
        out.path(),
    )
    .await?;
    if out.path().join(crate::lower::LICENSE_CHECK_FAILED).exists() {
        super::warn(&["License check failed; continuing because --allow-failure is set".into()]);
    } else {
        println!("License check passed");
    }
    Ok(())
}

pub(super) async fn boot_config(args: &Args, b: &BootConfig) -> crate::Result<()> {
    use crate::lower::{BOOT_CONFIG, BOOT_CONFIG_CREATE, BOOT_CONFIG_INPUT, BOOT_CONFIG_VALIDATE};
    let root = args.root()?;
    let (input, config) = (root.join(BOOT_CONFIG_INPUT), root.join(BOOT_CONFIG));
    let out = tempfile::tempdir().map_err(failed)?;
    match b {
        BootConfig::Create => {
            if !non_empty(&input) {
                return Err(failed(format!(
                    "No boot configuration file exists, please create one at {}",
                    input.display()
                )));
            }
            if non_empty(&config) {
                println!(
                    "Boot config exists at '{}', updating it with input {}",
                    config.display(),
                    input.display()
                );
            } else {
                println!("Creating a new boot config from input {}", input.display());
            }
            let missing = || format!("{} has no input", input.display());
            run_task(args, BOOT_CONFIG_CREATE, Vec::new(), missing, out.path()).await?;
            let built = out.path().join(BOOT_CONFIG);
            std::fs::copy(&built, &config)
                .map_err(|e| failed(format!("failed to write {}: {e}", config.display())))?;
            println!(
                "Boot configuration initrd may be found at {}",
                config.display()
            );
        }
        BootConfig::Validate => {
            let missing = || format!("there is no boot config at {}", config.display());
            if !non_empty(&config) {
                return Err(failed(missing()));
            }
            run_task(args, BOOT_CONFIG_VALIDATE, Vec::new(), missing, out.path()).await?;
            let list = out.path().join(format!("{BOOT_CONFIG}.list"));
            print!(
                "{}",
                std::fs::read_to_string(&list)
                    .map_err(|e| failed(format!("{}: {e}", list.display())))?
            );
        }
    }
    Ok(())
}

fn non_empty(path: &Path) -> bool {
    std::fs::metadata(path)
        .map(|m| m.len() > 0)
        .unwrap_or(false)
}

/// What a Secure Boot signing profile holds, as `build-sbkeys` checks it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Profile {
    Complete,
    /// Some files, but not all; this many are missing.
    Incomplete(usize),
    Missing,
}

/// Checks the profile in `dir` for every file signing needs: a local key pair (or a KMS config)
/// and the certificates and EFI variables, which differ for UKI images.
pub fn check_profile(dir: &Path, uki: bool) -> Profile {
    let has = |f: &str| non_empty(&dir.join(f));
    let signing = has("kms-sign.json")
        || if uki {
            has("uki-sign.key") && has("uki-sign.crt")
        } else {
            [
                "shim-sign.key",
                "shim-sign.crt",
                "code-sign.key",
                "code-sign.crt",
            ]
            .iter()
            .all(|f| has(f))
        };
    let required: &[&str] = if uki {
        &[
            "PK.crt",
            "KEK.crt",
            "db.crt",
            "efi-vars.json",
            "efi-vars.aws",
        ]
    } else {
        &[
            "PK.crt",
            "KEK.crt",
            "db.crt",
            "vendor.crt",
            "config-sign.key",
            "efi-vars.json",
            "efi-vars.aws",
        ]
    };
    let expected = 1 + required.len();
    let found = usize::from(signing) + required.iter().filter(|f| has(f)).count();
    match found {
        f if f == expected => Profile::Complete,
        0 => Profile::Missing,
        f => Profile::Incomplete(expected - f),
    }
}

/// Generates local keys with the project's `sbkeys/generate-local-sbkeys`, which drives docker
/// itself: the one host command that runs a subprocess (docs/pint/10).
pub(super) async fn sbkeys(args: &Args, s: &Sbkeys) -> crate::Result<()> {
    let Sbkeys::Generate(g) = s;
    let model = artifacts::load(args)?;
    let root = &model.root;
    let profile = root.join("sbkeys").join(&g.profile);
    let is_uki = |v: &crate::model::Variant| {
        matches!(
            v.manifest.image_format,
            Some(buildsys::manifest::ImageFormat::Uki)
        )
    };
    let uki = match &g.variant {
        Some(name) => is_uki(
            model
                .variants
                .get(name.as_str())
                .ok_or_else(|| Error::Unknown {
                    what: "variant".to_string(),
                    name: name.clone(),
                })?,
        ),
        None => !model.variants.is_empty() && model.variants.values().all(is_uki),
    };
    match check_profile(&profile, uki) {
        Profile::Complete => return Ok(()),
        Profile::Incomplete(missing) => {
            return Err(failed(format!(
                "Incomplete Secure Boot signing profile found in {}.\nMissing {missing} files.",
                profile.display()
            )));
        }
        Profile::Missing => {}
    }
    eprintln!(
        "No Secure Boot signing profile found in {}.",
        profile.display()
    );
    eprintln!("Generating local keys.");
    let sdk = (model.lock.as_ref())
        .and_then(|lock| lock.images.get(&crate::lower::sdk_addr(&model)))
        .map(|image| image.uri.clone())
        .ok_or_else(|| failed("the SDK is not resolved; run `pint update` first"))?;
    std::fs::create_dir_all(&profile)
        .map_err(|e| failed(format!("failed to create {}: {e}", profile.display())))?;
    let script = root.join("sbkeys").join("generate-local-sbkeys");
    let status = tokio::process::Command::new(&script)
        .arg("--sdk-image")
        .arg(&sdk)
        .arg("--output-dir")
        .arg(&profile)
        .status()
        .await
        .map_err(|e| failed(format!("failed to run {}: {e}", script.display())))?;
    if !status.success() {
        return Err(failed(format!("{} failed ({status})", script.display())));
    }
    Ok(())
}

#[cfg(test)]
mod test {
    use super::*;
    use edo::storage::{Artifact, Config, Digest, Id, MediaType};
    use std::collections::BTreeMap;

    fn args(root: &Path, storage: &Path, command: &[&str]) -> Args {
        use clap::Parser;
        let mut argv = vec![
            "pint".to_string(),
            "--project".into(),
            root.display().to_string(),
            "--storage".into(),
            storage.display().to_string(),
            "--event-log".into(),
            "none".into(),
        ];
        argv.extend(command.iter().map(|s| s.to_string()));
        Args::try_parse_from(argv).unwrap()
    }

    fn digest(seed: &str) -> Digest {
        let mut builder = Digest::builder();
        builder.update(seed);
        builder.build()
    }

    async fn save(ctx: &edo::context::Context, id: &Id) {
        let artifact = Artifact::builder()
            .config(Config::builder().id(id.clone()).build())
            .media_type(MediaType::Manifest)
            .layers(Vec::new())
            .build();
        ctx.storage().safe_save(&artifact).await.unwrap();
    }

    async fn stored(args: &Args) -> std::collections::BTreeSet<Id> {
        let (ctx, _) = create_context(args, "<test>", Vec::new(), LockMode::Locked)
            .await
            .unwrap();
        ctx.storage().safe_list().await.unwrap()
    }

    /// An earlier build of a transform, with the same prefix and other inputs, is pruned; the
    /// current one and artifacts of other prefixes stay. `--all` removes everything.
    #[tokio::test]
    async fn prune_keeps_the_current_builds() {
        let (dir, root) = crate::test_util::project_copy("local-kit");
        let storage = dir.path().join("storage");
        let prune_args = args(&root, &storage, &["prune"]);
        let (ctx, model) = create_context(&prune_args, "<test>", Vec::new(), LockMode::Locked)
            .await
            .unwrap();
        let package = model.packages.keys().next().unwrap();
        let at = super::super::parse_addr(&crate::lower::package_addr(package, None)).unwrap();
        let current = (ctx.get_transform(&at).unwrap())
            .get_unique_id(&ctx.get_handle())
            .await
            .unwrap();
        let mut earlier = current.clone();
        earlier.set_digest(digest("an earlier build"));
        let unrelated = Id::builder()
            .name("unrelated")
            .digest(digest("unrelated"))
            .build();
        for id in [&current, &earlier, &unrelated] {
            save(&ctx, id).await;
        }
        drop(ctx);

        let none = Prune {
            all: false,
            legacy: false,
            go_vendor: false,
            cargo: false,
        };
        prune(&prune_args, &none).await.unwrap();
        let left = stored(&prune_args).await;
        assert!(left.contains(&current), "{left:?}");
        assert!(left.contains(&unrelated), "{left:?}");
        assert!(!left.contains(&earlier), "{left:?}");

        prune(&prune_args, &Prune { all: true, ..none })
            .await
            .unwrap();
        assert!(stored(&prune_args).await.is_empty());
    }

    /// `--legacy` removes the `build/` directories `clean` does, and nothing else.
    #[tokio::test]
    async fn prune_legacy_removes_build_dirs() {
        let (dir, root) = crate::test_util::project_copy("local-kit");
        let storage = dir.path().join("storage");
        let prune_args = args(&root, &storage, &["prune", "--legacy"]);
        for d in legacy_dirs(&root) {
            std::fs::create_dir_all(d.join("x")).unwrap();
        }
        let kept = root.join("build/keep");
        std::fs::create_dir_all(&kept).unwrap();
        let p = Prune {
            all: false,
            legacy: true,
            go_vendor: false,
            cargo: false,
        };
        prune(&prune_args, &p).await.unwrap();
        for d in legacy_dirs(&root) {
            assert!(!d.exists(), "{} remains", d.display());
        }
        assert!(kept.exists());
    }

    /// `check advisories` fails on an advisory the specs don't satisfy and passes otherwise.
    #[test]
    fn checks_advisories() {
        if which_rpmspec().is_none() {
            eprintln!("skipping: rpmspec is not installed");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let pkg = root.join("packages/libfoo");
        std::fs::create_dir_all(&pkg).unwrap();
        std::fs::write(
            pkg.join("libfoo.spec"),
            "Name: bottlerocket-libfoo\nVersion: 1.2\nRelease: 1\nSummary: s\nLicense: MIT\n\
             %description\nd\n",
        )
        .unwrap();
        let advisory = |patched: &str| {
            format!(
                "[advisory]\nid = \"BRSA-1\"\ntitle = \"t\"\ncve = \"CVE-2026-12345\"\n\
                 severity = \"high\"\ndescription = \"d\"\n[[advisory.products]]\n\
                 package-name = \"libfoo\"\npatched-version = \"{patched}\"\n\
                 patched-epoch = \"0\"\n[updateinfo]\nissue-date = 2026-01-01\nversion = \"1\"\n"
            )
        };
        let advisories = root.join("advisories/1.0");
        std::fs::create_dir_all(&advisories).unwrap();
        let check = CheckAdvisories {
            advisories_dir: Some(root.join("advisories")),
            packages_dir: Some(root.join("packages")),
            os_prefix: Some("bottlerocket-".to_string()),
        };
        let args = args(root, &root.join("storage"), &["check", "advisories"]);

        std::fs::write(advisories.join("BRSA-1.toml"), advisory("1.1")).unwrap();
        check_advisories(&args, &check).unwrap();
        std::fs::write(advisories.join("BRSA-1.toml"), advisory("1.3")).unwrap();
        let err = check_advisories(&args, &check).unwrap_err();
        assert!(err.to_string().contains("BRSA-1"), "{err}");

        // By default the prefix is `rpm --eval %{_cross_os}`: on a host without the SDK's macros
        // it is the macro's literal text, which is how rpmspec names the package too.
        std::fs::write(
            pkg.join("libfoo.spec"),
            "Name: %{_cross_os}libfoo\nVersion: 1.2\nRelease: 1\nSummary: s\nLicense: MIT\n\
             %description\nd\n",
        )
        .unwrap();
        let check = CheckAdvisories {
            os_prefix: None,
            ..check
        };
        let err = check_advisories(&args, &check).unwrap_err();
        assert!(err.to_string().contains("BRSA-1"), "{err}");
        std::fs::write(advisories.join("BRSA-1.toml"), advisory("1.1")).unwrap();
        check_advisories(&args, &check).unwrap();
    }

    fn which_rpmspec() -> Option<PathBuf> {
        std::env::var_os("PATH")?
            .to_str()?
            .split(':')
            .map(|d| Path::new(d).join("rpmspec"))
            .find(|p| p.exists())
    }

    /// The unique ids of every transform of the project at `root`.
    async fn unique_ids(root: &Path, storage: &Path) -> BTreeMap<String, String> {
        let a = args(root, storage, &["prune"]);
        let lowered = schema(&a, false, &[]).unwrap();
        let (ctx, _) = create_context(&a, "<ids>", Vec::new(), LockMode::Locked)
            .await
            .unwrap();
        let mut ids = BTreeMap::new();
        for addr in lowered.schema.transforms().keys() {
            let transform = ctx.get_transform(addr).unwrap();
            // Images need a signing profile, which the test projects lack.
            let id = match transform.get_unique_id(&ctx.get_handle()).await {
                Ok(id) => id.to_string(),
                Err(_) => "<unresolved>".to_string(),
            };
            ids.insert(addr.to_string(), id);
        }
        ids
    }

    /// `pint migrate` keeps the project's transforms. Their unique ids change, as each item's
    /// directory is a build input of it and of what depends on it, and `package.toml` (or
    /// `kit.toml`, `variant.toml`) replaces its `Cargo.toml` there: one rebuild follows.
    #[tokio::test]
    async fn migration_keeps_transforms() {
        for name in ["local-kit", "external-kit"] {
            let (dir, root) = crate::test_util::project_copy(name);
            let storage = dir.path().join("storage");
            let before = unique_ids(&root, &storage).await;
            crate::migrate::migrate(&root, &Default::default()).unwrap();
            let after = unique_ids(&root, &storage).await;
            assert_eq!(
                before.keys().collect::<Vec<_>>(),
                after.keys().collect::<Vec<_>>(),
                "{name}"
            );
            for (addr, id) in &before {
                assert_eq!(
                    id == "<unresolved>",
                    after[addr] == "<unresolved>",
                    "{name}: {addr}"
                );
            }
            let resolved = before.values().filter(|id| *id != "<unresolved>").count();
            assert!(
                resolved > before.len() / 2,
                "{name}: {resolved} of {}",
                before.len()
            );
        }
    }

    /// The profile check counts files as `build-sbkeys` does.
    #[test]
    fn checks_sbkeys_profiles() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let write = |names: &[&str]| {
            for n in names {
                std::fs::write(p.join(n), "x").unwrap();
            }
        };
        assert_eq!(check_profile(p, false), Profile::Missing);
        write(&["PK.crt", "KEK.crt"]);
        assert_eq!(check_profile(p, false), Profile::Incomplete(6));
        write(&[
            "db.crt",
            "vendor.crt",
            "config-sign.key",
            "efi-vars.json",
            "efi-vars.aws",
        ]);
        assert_eq!(check_profile(p, false), Profile::Incomplete(1));
        // A UKI profile needs no vendor.crt or config-sign.key, only a signing identity.
        assert_eq!(check_profile(p, true), Profile::Incomplete(1));
        write(&["kms-sign.json"]);
        assert_eq!(check_profile(p, false), Profile::Complete);
        assert_eq!(check_profile(p, true), Profile::Complete);
        // An empty file does not count, as `[ -s ]` does not.
        std::fs::write(p.join("efi-vars.aws"), "").unwrap();
        assert_eq!(check_profile(p, true), Profile::Incomplete(1));
    }

    /// The SDK tasks are lowered when the project has their inputs.
    #[test]
    fn lowers_sdk_tasks() {
        use crate::lower::{
            BOOT_CONFIG_CREATE, BOOT_CONFIG_VALIDATE, CHECK_LICENSES, Options, to_edo_with,
        };
        let lower = |root: &Path| {
            let model = crate::load::load(root, &Default::default()).unwrap().model;
            let schema = to_edo_with(&model, &Options::new(&model, &Default::default())).unwrap();
            schema
                .transforms()
                .iter()
                .map(|(addr, e)| (addr.to_string(), e.clone()))
                .collect::<std::collections::BTreeMap<_, _>>()
        };
        // project1's packages build from `sources/`; local-kit's don't.
        let (_dir, root) = crate::test_util::project_copy("project1");
        let transforms = lower(&root);
        let licenses = &transforms[CHECK_LICENSES];
        assert_eq!(licenses.kind, "sdk-task");
        assert_eq!(
            licenses.environment.as_ref().map(|a| a.to_string()),
            Some(crate::lower::SDK_ISOLATED.to_string())
        );
        assert_eq!(licenses.config["script"], "check-licenses");
        assert!(
            licenses.config["stage"]
                .as_object()
                .unwrap()
                .contains_key(crate::lower::SOURCES_VENDOR)
        );
        // Its Go module is vendored into storage, and overlaid on `sources/` for the packages
        // that build from it (`fetch-vendored`).
        let go = &transforms[crate::lower::SOURCES_GO_VENDOR];
        assert_eq!(go.kind, "sdk-task");
        assert_eq!(
            go.environment.as_ref().map(|a| a.to_string()),
            Some(crate::lower::SDK_OPEN.to_string())
        );
        assert_eq!(go.config["script"], "vendor-go-sources");
        assert_eq!(go.config["args"][2], "hello-go");
        let using: Vec<&str> = (transforms.iter())
            .filter(|(_, e)| e.kind == "rpm" && e.config.contains_key("go-vendored"))
            .map(|(addr, _)| addr.as_str())
            .collect();
        assert!(!using.is_empty());

        // local-kit's `sources/` is a Cargo workspace that no package builds from: its licenses
        // are still checked, as the `check-licenses` task checks them, but nothing is vendored
        // for Go.
        let (_dir, root) = crate::test_util::project_copy("local-kit");
        let transforms = lower(&root);
        assert!(transforms.contains_key(CHECK_LICENSES));
        assert!(transforms.contains_key(crate::lower::SOURCES_VENDOR));
        assert!(!transforms.contains_key(crate::lower::SOURCES_GO_VENDOR));
        assert!(!transforms.contains_key(BOOT_CONFIG_CREATE));
        assert!(!transforms.contains_key(BOOT_CONFIG_VALIDATE));

        std::fs::write(root.join("bootconfig-input"), "kernel.x = 1\n").unwrap();
        let transforms = lower(&root);
        assert_eq!(
            transforms[BOOT_CONFIG_CREATE].config["args"],
            serde_json::json!([
                "create",
                "--input={home}/inputs/bootconfig-input",
                "--config={home}/output/bootconfig.data"
            ])
        );
        assert!(!transforms.contains_key(BOOT_CONFIG_VALIDATE));
        std::fs::write(root.join("bootconfig.data"), "initrd").unwrap();
        let transforms = lower(&root);
        let create = &transforms[BOOT_CONFIG_CREATE].config["args"];
        assert_eq!(create[3], "--base={home}/inputs/bootconfig.data");
        assert!(transforms.contains_key(BOOT_CONFIG_VALIDATE));
    }

    #[test]
    fn parses_host_commands() {
        use clap::Parser;
        let parse = |argv: &[&str]| {
            Args::try_parse_from(std::iter::once("pint").chain(argv.iter().copied()))
        };
        for ok in [
            &["predict-pcrs", "--ami-id", "ami-1", "--region", "us-west-2"][..],
            &[
                "predict-pcrs",
                "--variant",
                "aws-dev",
                "--platform",
                "metal",
            ],
            &["repro", "resolve", "--ami-id", "ami-1"],
            &["repro", "download", "--ami-id", "ami-1", "--out-dir", "d"],
            &["repro", "compare", "--expected", "e", "--actual", "a"],
            &["repro", "compare", "--variant", "aws-dev", "--actual", "a"],
            &["check", "advisories", "--os-prefix", "x-"],
            &["prune", "--all", "--legacy", "--go-vendor", "--cargo"],
        ] {
            assert!(parse(ok).is_ok(), "{ok:?}: {}", parse(ok).unwrap_err());
        }
        for err in [
            &["predict-pcrs"][..],
            &["predict-pcrs", "--ami-id", "a", "--variant", "v"],
            &["predict-pcrs", "--ami-id", "a", "--platform", "metal"],
            &["repro", "compare", "--actual", "a"],
        ] {
            assert!(parse(err).is_err(), "{err:?} parsed");
        }
    }

    #[test]
    fn legacy_dirs_match_clean() {
        let (_dir, root) = crate::test_util::project_copy("local-kit");
        let build = root.join("build");
        let names: Vec<PathBuf> = legacy_dirs(&root)
            .iter()
            .map(|d| d.strip_prefix(&build).unwrap().to_path_buf())
            .collect();
        let expected: Vec<PathBuf> = [
            "rpms",
            "kits",
            "external-kits",
            "images",
            "logs",
            "state",
            "metadata",
            "repos",
            "tools",
        ]
        .iter()
        .map(PathBuf::from)
        .collect();
        assert_eq!(names, expected);
        assert_eq!(makefile_dir("CARGO_HOME", &root), root.join(".cargo"));
        assert_eq!(
            makefile_dir("GO_MOD_CACHE", &root),
            root.join(".gomodcache/pkg/mod")
        );
    }
}
