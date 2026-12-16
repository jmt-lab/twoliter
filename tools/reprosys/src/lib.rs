//! Reproducibility checks for Bottlerocket AMIs. Subcommands print JSON for twoliter.

mod ami;
mod compare;
mod disk;
mod download;
mod erofs;
mod error;
mod eventlog;
mod fsfiles;
mod pe;
mod summary;
mod verity;

pub use ami::AmiInfo;
/// The comparison behind `reprosys compare`, for callers that compare images themselves.
pub use compare::{compare as compare_images, ImageReport, RegionReport, Report, Verdict};
pub use download::Downloaded;
pub use error::Result;

use clap::{Args as ClapArgs, Parser, Subcommand};
use pcrsys::aws::build_client_config;
use serde::Serialize;
use snafu::{OptionExt, ResultExt};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use tokio::signal::unix::{signal, SignalKind};

/// Exit code of `compare` when the comparison ran but verification failed.
pub const EXIT_NOT_VERIFIED: u8 = 2;

#[derive(Parser)]
#[command(
    version,
    about = "Check that a Bottlerocket AMI can be reproduced from source"
)]
struct Args {
    #[command(subcommand)]
    command: Command,
}

/// Selects an AMI and the AWS credentials to reach it.
#[derive(ClapArgs, Debug)]
pub struct AwsArgs {
    /// AMI ID (e.g., ami-0123456789abcdef0)
    #[arg(long)]
    pub ami_id: String,

    /// AWS region to use
    #[arg(long)]
    pub region: Option<String>,

    /// AWS profile to use
    #[arg(long)]
    pub profile: Option<String>,
}

#[derive(Subcommand)]
enum Command {
    /// Print the variant, architecture, version and build ID that produced an AMI
    Resolve {
        #[command(flatten)]
        aws: AwsArgs,
    },

    /// Download an AMI's root and data snapshots as raw images
    Download {
        #[command(flatten)]
        aws: AwsArgs,

        /// Directory to write root.img and data.img into
        #[arg(long)]
        out_dir: PathBuf,
    },

    /// Compare a rebuilt image against a downloaded one
    Compare(CompareArgs),
}

/// Inputs to `compare`.
#[derive(ClapArgs)]
pub struct CompareArgs {
    /// Image rebuilt from source
    #[arg(long)]
    pub expected: PathBuf,

    /// Image downloaded from the AMI
    #[arg(long)]
    pub actual: PathBuf,

    /// Data image rebuilt from source. If only one of the data images is
    /// given, verification fails.
    #[arg(long)]
    pub expected_data: Option<PathBuf>,

    /// Data image downloaded from the AMI
    #[arg(long)]
    pub actual_data: Option<PathBuf>,

    /// Also write the JSON report to this file
    #[arg(long)]
    pub report: Option<PathBuf>,

    /// Write a detailed log of every comparison step to this file, as JSON
    /// Lines
    #[arg(long)]
    pub log: Option<PathBuf>,

    /// The AMI's description, as printed by `resolve`, for the summary and the log
    #[arg(long)]
    pub ami_info: Option<PathBuf>,

    /// Print a summary of the report instead of the report
    #[arg(long, requires = "ami_info")]
    pub summary: bool,

    /// List every differing file, full hashes and the notes in the summary
    #[arg(long)]
    pub verbose: bool,

    /// The twoliter version that rebuilt the image, for the log
    #[arg(long)]
    pub twoliter_version: Option<String>,

    /// The source checkout the image was rebuilt from, for the log
    #[arg(long)]
    pub source_dir: Option<PathBuf>,
}

/// What `download` printed: the AMI and the images written.
#[derive(Serialize)]
pub struct DownloadOutput {
    pub ami: ami::AmiInfo,
    #[serde(flatten)]
    pub images: download::Downloaded,
}

struct Clients {
    ec2: aws_sdk_ec2::Client,
    ebs: aws_sdk_ebs::Client,
    region: String,
    account: String,
}

impl Clients {
    async fn new(aws: &AwsArgs) -> Result<Self> {
        let config = build_client_config(aws.region.as_ref(), aws.profile.as_ref()).await;
        let region = config
            .region()
            .map(|r| r.to_string())
            .whatever_context("no AWS region configured; pass --region")?;
        let identity = aws_sdk_sts::Client::new(&config)
            .get_caller_identity()
            .send()
            .await
            .whatever_context("failed to get caller identity; check AWS credentials")?;
        let account = identity
            .account()
            .whatever_context("caller identity has no account")?
            .to_string();
        Ok(Self {
            ec2: aws_sdk_ec2::Client::new(&config),
            ebs: aws_sdk_ebs::Client::new(&config),
            region,
            account,
        })
    }

    async fn resolve(&self, ami_id: &str) -> Result<ami::AmiInfo> {
        ami::resolve(&self.ec2, &self.account, ami_id).await
    }
}

fn print_json<T: Serialize>(value: &T) -> Result<String> {
    let json =
        serde_json::to_string_pretty(value).whatever_context("failed to serialize output")?;
    println!("{json}");
    Ok(json)
}

/// Compares a rebuilt image against a downloaded one (`reprosys compare`).
///
/// Prints the report (or its summary) and writes the optional report and log files, then returns
/// the verdict; the CLI exits with [`EXIT_NOT_VERIFIED`] when it is [`Verdict::Failed`].
pub fn compare(args: CompareArgs) -> Result<Verdict> {
    let info = (args.ami_info.as_ref())
        .map(|path| -> Result<ami::AmiInfo> {
            let json = std::fs::read(path)
                .whatever_context(format!("failed to read {}", path.display()))?;
            serde_json::from_slice(&json)
                .whatever_context(format!("failed to parse {}", path.display()))
        })
        .transpose()?;
    if let Some(path) = &args.log {
        eventlog::open(path)?;
        eventlog::event(
            "verify",
            serde_json::json!({
                "twoliter_version": args.twoliter_version,
                "ami": info,
                "source_dir": args.source_dir,
                "rebuilt_image": args.expected,
                "rebuilt_data_image": args.expected_data,
                "published_image": args.actual,
                "published_data_image": args.actual_data,
            }),
        );
    }
    let result = compare::compare(
        &args.expected,
        &args.actual,
        args.expected_data.as_deref(),
        args.actual_data.as_deref(),
    );
    if let Err(e) = &result {
        eventlog::error(snafu::Report::from_error(e));
    }
    let closed = eventlog::close();
    let result = result?;
    closed?;
    let json = match &info {
        Some(info) if args.summary => {
            print!("{}", summary::summary(&result, info, args.verbose));
            serde_json::to_string_pretty(&result).whatever_context("failed to serialize report")?
        }
        _ => print_json(&result)?,
    };
    if let Some(path) = args.report {
        std::fs::write(&path, json)
            .whatever_context(format!("failed to write {}", path.display()))?;
    }
    Ok(result.verdict)
}

/// Resolves the variant, architecture, version and build ID that produced an AMI
/// (`reprosys resolve`).
pub async fn resolve(aws: &AwsArgs) -> Result<AmiInfo> {
    Clients::new(aws).await?.resolve(&aws.ami_id).await
}

/// Downloads an AMI's root and data snapshots as raw images into `out_dir` (`reprosys download`).
///
/// Snapshot copies are deleted if the process is interrupted with SIGINT or SIGTERM.
pub async fn download(aws: &AwsArgs, out_dir: &Path) -> Result<DownloadOutput> {
    let clients = Clients::new(aws).await?;
    let info = clients.resolve(&aws.ami_id).await?;
    let downloader = download::Downloader::new(clients.ec2, clients.ebs, clients.region);
    // Delete snapshot copies when interrupted.
    let mut sigint = signal(SignalKind::interrupt()).whatever_context("failed to handle SIGINT")?;
    let mut sigterm =
        signal(SignalKind::terminate()).whatever_context("failed to handle SIGTERM")?;
    let images = tokio::select! {
        images = downloader.download(&info, out_dir) => images?,
        _ = sigint.recv() => {
            downloader.cleanup().await;
            snafu::whatever!("interrupted");
        }
        _ = sigterm.recv() => {
            downloader.cleanup().await;
            snafu::whatever!("terminated");
        }
    };
    Ok(DownloadOutput { ami: info, images })
}

async fn run_args(args: Args) -> Result<ExitCode> {
    match args.command {
        Command::Resolve { aws } => {
            print_json(&resolve(&aws).await?)?;
        }
        Command::Download { aws, out_dir } => {
            print_json(&download(&aws, &out_dir).await?)?;
        }
        Command::Compare(args) => {
            return Ok(match compare(args)? {
                Verdict::Verified => ExitCode::SUCCESS,
                Verdict::Failed => ExitCode::from(EXIT_NOT_VERIFIED),
            })
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// Runs reprosys with the given command line (including the program name).
///
/// Errors are printed to stderr as `Error: <report>` and give exit code 1; a `compare` that ran
/// but did not verify gives exit code 2; clap handles `--help` and usage errors itself. This
/// builds a multi-threaded tokio runtime, so it must not be called from within a runtime.
pub fn run<I, T>(args: I) -> ExitCode
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let args = Args::try_parse_from(args).unwrap_or_else(|e| e.exit());
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("Failed building the Runtime");
    match runtime.block_on(run_args(args)) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("Error: {}", snafu::Report::from_error(e));
            ExitCode::FAILURE
        }
    }
}
