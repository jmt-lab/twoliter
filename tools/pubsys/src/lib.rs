/*!
`pubsys` simplifies the process of publishing Bottlerocket updates.

Currently implemented:
* building repos, whether starting from an existing repo or from scratch
* validating repos by loading them and retrieving their targets
* checking for repository metadata expirations within specified number of days
* refreshing and re-signing repos' non-root metadata files
* registering and copying EC2 AMIs
* Marking EC2 AMIs public (or private again)
* setting SSM parameters based on built AMIs
* promoting SSM parameters from versioned entries to named (e.g. 'latest')
* validating SSM parameters by comparing the returned parameters in a region to a given list of parameters

To be implemented:
* high-level document describing pubsys usage with examples

Configuration comes from:
* command-line parameters, to specify basic options and paths to the below files
* Infra.toml, for repo and AMI configuration
* Release.toml, for migrations
* Policy files for repo metadata expiration and update wave timing
*/

pub mod aws;
pub mod frompath;
pub mod kit;
pub mod repo;
pub mod vmware;

use bytes::Bytes;
use clap::Parser;
use futures::Stream;
use futures::TryStreamExt;
use semver::Version;
use simplelog::{CombinedLogger, Config as LogConfig, ConfigBuilder, LevelFilter, SimpleLogger};
use snafu::ResultExt;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{ExitCode, Termination};
use std::result::Result as StdResult;
use tough::error::Error as ToughError;

/// Runs pubsys with the given command line (including the program name).
///
/// Errors are printed to stderr as `Error: <report>` and give exit code 1; clap handles `--help`
/// and usage errors itself. This builds a multi-threaded tokio runtime, so it must not be called
/// from within a runtime.
pub fn run<I, T>(args: I) -> ExitCode
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    // Like `#[tokio::main]`, the runtime is dropped before the error is reported.
    let result = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("Failed building the Runtime")
        .block_on(run_args(args));
    snafu::Report::from(result).report()
}

async fn run_args<I, T>(args: I) -> Result<()>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    // Parse and store the args passed to the program
    let args = Args::try_parse_from(args).unwrap_or_else(|e| e.exit());

    // SimpleLogger will send errors to stderr and anything less to stdout.
    // To reduce verbosity of messages related to the AWS SDK for Rust we need
    // to spin up two loggers, setting different levels for each. This allows
    // us to retain the mixed logging of stdout/stderr in simplelog.
    match args.log_level {
        LevelFilter::Info => {
            CombinedLogger::init(vec![
                SimpleLogger::new(
                    LevelFilter::Info,
                    ConfigBuilder::new()
                        .add_filter_ignore_str("aws_config")
                        .add_filter_ignore_str("aws_credential_types")
                        .add_filter_ignore_str("aws_smithy")
                        .add_filter_ignore_str("tracing::span")
                        .build(),
                ),
                SimpleLogger::new(
                    LevelFilter::Warn,
                    ConfigBuilder::new()
                        .add_filter_allow_str("aws_config")
                        .add_filter_allow_str("aws_credential_types")
                        .add_filter_allow_str("aws_smithy")
                        .add_filter_allow_str("tracing::span")
                        .build(),
                ),
            ])
            .context(error::LoggerSnafu)?;
        }
        _ => {
            SimpleLogger::init(args.log_level, LogConfig::default()).context(error::LoggerSnafu)?
        }
    }

    let infra = args.infra_config_path.as_path();
    match args.subcommand {
        SubCommands::Repo(ref a) => build_repo(infra, a).await,
        SubCommands::ValidateRepo(ref a) => validate_repo(infra, a).await,
        SubCommands::CheckRepoExpirations(ref a) => check_repo_expirations(infra, a).await,
        SubCommands::RefreshRepo(ref a) => refresh_repo(infra, a).await,
        SubCommands::FetchVariant(ref a) => fetch_variant(infra, a).await,
        SubCommands::Ami(ref a) => build_ami(infra, a).await,
        SubCommands::PublishAmi(ref a) => publish_ami(infra, a).await,
        SubCommands::Ssm(ref a) => build_ssm(infra, a).await,
        SubCommands::PromoteSsm(ref a) => promote_ssm(infra, a).await,
        SubCommands::ValidateSsm(ref a) => validate_ssm(infra, a).await,
        SubCommands::ValidateAmi(ref a) => validate_ami(infra, a).await,
        SubCommands::UploadOva(ref a) => upload_ova(infra, a).await,
        #[cfg(feature = "publish-kit")]
        SubCommands::PublishKit(ref a) => publish_kit(infra, a).await,
    }
}

/// Defines a typed library entry point that runs one subcommand against an Infra.toml path.
///
/// These do not set up logging or a runtime: the caller owns both.
macro_rules! entry_point {
    ($(#[$doc:meta])* $name:ident, $args:ty, $run:path, $snafu:ident) => {
        $(#[$doc])*
        pub async fn $name(infra_config_path: &Path, args: &$args) -> Result<()> {
            Ok($run(infra_config_path, args).await.context(error::$snafu)?)
        }
    };
}

entry_point!(
    /// `pubsys repo`: builds a TUF repo from the given images.
    build_repo, repo::RepoArgs, repo::run, RepoSnafu
);
entry_point!(
    /// `pubsys validate-repo`
    validate_repo, repo::validate_repo::ValidateRepoArgs, repo::validate_repo::run, ValidateRepoSnafu
);
entry_point!(
    /// `pubsys check-repo-expirations`
    check_repo_expirations,
    repo::check_expirations::CheckExpirationsArgs,
    repo::check_expirations::run,
    CheckExpirationsSnafu
);
entry_point!(
    /// `pubsys refresh-repo`
    refresh_repo, repo::refresh_repo::RefreshRepoArgs, repo::refresh_repo::run, RefreshRepoSnafu
);
entry_point!(
    /// `pubsys fetch-variant`
    fetch_variant, repo::fetch_variant::FetchVariantArgs, repo::fetch_variant::run, FetchVariantSnafu
);
entry_point!(
    /// `pubsys ami`: registers and copies AMIs.
    build_ami, aws::ami::AmiArgs, aws::ami::run, AmiSnafu
);
entry_point!(
    /// `pubsys publish-ami`: grants or revokes AMI launch permissions.
    publish_ami, aws::publish_ami::Who, aws::publish_ami::run, PublishAmiSnafu
);
entry_point!(
    /// `pubsys validate-ami`
    validate_ami, aws::validate_ami::ValidateAmiArgs, aws::validate_ami::run, ValidateAmiSnafu
);
entry_point!(
    /// `pubsys ssm`: sets SSM parameters for built AMIs.
    build_ssm, aws::ssm::SsmArgs, aws::ssm::run, SsmSnafu
);
entry_point!(
    /// `pubsys promote-ssm`
    promote_ssm, aws::promote_ssm::PromoteArgs, aws::promote_ssm::run, PromoteSsmSnafu
);
entry_point!(
    /// `pubsys validate-ssm`
    validate_ssm, aws::validate_ssm::ValidateSsmArgs, aws::validate_ssm::run, ValidateSsmSnafu
);
entry_point!(
    /// `pubsys upload-ova`
    upload_ova, vmware::upload_ova::UploadArgs, vmware::upload_ova::run, UploadOvaSnafu
);
#[cfg(feature = "publish-kit")]
entry_point!(
    /// `pubsys publish-kit`
    publish_kit, kit::publish_kit::PublishKitArgs, kit::publish_kit::run, PublishKitSnafu
);

/// Automates publishing of Bottlerocket updates
#[derive(Debug, Parser)]
pub(crate) struct Args {
    #[arg(global = true, long, default_value = "INFO")]
    /// How much detail to log; from least to most: ERROR, WARN, INFO, DEBUG, TRACE
    log_level: LevelFilter,

    #[arg(long)]
    /// Path to Infra.toml (NOTE: must be specified before subcommand)
    infra_config_path: PathBuf,

    #[command(subcommand)]
    subcommand: SubCommands,
}

#[derive(Debug, Parser)]
enum SubCommands {
    Repo(Box<repo::RepoArgs>),
    ValidateRepo(Box<repo::validate_repo::ValidateRepoArgs>),
    CheckRepoExpirations(Box<repo::check_expirations::CheckExpirationsArgs>),
    RefreshRepo(Box<repo::refresh_repo::RefreshRepoArgs>),
    FetchVariant(Box<repo::fetch_variant::FetchVariantArgs>),
    Ami(Box<aws::ami::AmiArgs>),
    PublishAmi(Box<aws::publish_ami::Who>),
    ValidateAmi(Box<aws::validate_ami::ValidateAmiArgs>),

    Ssm(Box<aws::ssm::SsmArgs>),
    PromoteSsm(Box<aws::promote_ssm::PromoteArgs>),
    ValidateSsm(Box<aws::validate_ssm::ValidateSsmArgs>),

    UploadOva(Box<vmware::upload_ova::UploadArgs>),

    #[cfg(feature = "publish-kit")]
    PublishKit(Box<kit::publish_kit::PublishKitArgs>),
}

/// Parses a SemVer, stripping a leading 'v' if present
pub(crate) fn friendly_version(
    mut version_str: &str,
) -> std::result::Result<Version, semver::Error> {
    if version_str.starts_with('v') {
        version_str = &version_str[1..];
    };

    Version::parse(version_str)
}

type BytesResult = StdResult<Bytes, ToughError>;

pub(crate) async fn read_stream(
    stream: impl Stream<Item = BytesResult> + Send,
) -> StdResult<Vec<u8>, Box<ToughError>> {
    stream
        .try_fold(Vec::new(), |mut acc, bytes| {
            acc.extend(bytes.as_ref());
            std::future::ready(Ok(acc))
        })
        .await
        .map_err(Box::new)
}

mod error {
    use snafu::Snafu;

    #[derive(Debug, Snafu)]
    #[snafu(visibility(pub(super)))]
    pub(super) enum Error {
        #[snafu(display("Failed to build AMI: {}", source))]
        Ami { source: crate::aws::ami::Error },

        #[snafu(display("Failed to fetch variant: {}", source))]
        FetchVariant {
            source: crate::repo::fetch_variant::Error,
        },

        #[snafu(display("Logger setup error: {}", source))]
        Logger { source: log::SetLoggerError },

        #[snafu(display(
            "Error during publish-ami command: {}: {}",
            publish_ami_message(source),
            source
        ))]
        PublishAmi {
            source: crate::aws::publish_ami::Error,
        },

        #[snafu(display("Failed to promote SSM: {}", source))]
        PromoteSsm {
            source: crate::aws::promote_ssm::Error,
        },

        #[snafu(display("Failed to build repo: {}", source))]
        Repo { source: crate::repo::Error },

        #[snafu(display("Failed to validate repository: {}", source))]
        ValidateRepo {
            source: crate::repo::validate_repo::Error,
        },

        #[snafu(display("Check expirations error: {}", source))]
        CheckExpirations {
            source: crate::repo::check_expirations::Error,
        },

        #[snafu(display("Failed to refresh repository metadata: {}", source))]
        RefreshRepo {
            source: crate::repo::refresh_repo::Error,
        },

        #[snafu(display("Failed to update SSM: {}", source))]
        Ssm { source: crate::aws::ssm::Error },

        #[snafu(display("Failed to upload OVA: {}", source))]
        UploadOva {
            source: crate::vmware::upload_ova::Error,
        },

        #[snafu(display("Failed to validate SSM parameters: {}", source))]
        ValidateSsm {
            source: crate::aws::validate_ssm::Error,
        },

        #[snafu(display("Failed to validate EC2 images: {}", source))]
        ValidateAmi {
            source: crate::aws::validate_ami::Error,
        },

        #[cfg(feature = "publish-kit")]
        #[snafu(display("Failed to publish kit: {}", source))]
        PublishKit {
            source: crate::kit::publish_kit::Error,
        },
    }

    fn publish_ami_message(error: &crate::aws::publish_ami::Error) -> String {
        match error.amis_affected() {
            0 => String::from("No AMI permissions were updated"),
            1 => String::from("Permissions for 1 AMI were updated, the rest failed"),
            n => format!("Permissions for {n} AMIs were updated, the rest failed"),
        }
    }
}
/// An error from a pubsys entry point.
#[derive(Debug)]
pub struct Error(Box<error::Error>);

impl From<error::Error> for Error {
    fn from(error: error::Error) -> Self {
        Self(Box::new(error))
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.0.source()
    }
}

/// The result of a pubsys entry point.
pub type Result<T> = std::result::Result<T, Error>;
