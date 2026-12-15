//! `pint-diff`: compares builds of one project by twoliter and by `pint build --legacy-layout`
//! (docs/pint/11 §3).

use clap::{Parser, Subcommand};
use pint_diff::run::{build_and_diff, default_targets, Target, Tools};
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Parser)]
#[command(about = "Compare the build/ outputs of twoliter and pint")]
struct Args {
    /// The target architecture.
    #[arg(long, global = true, default_value = std::env::consts::ARCH)]
    arch: String,
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Compare two project roots that are already built.
    Compare {
        /// The reference build, e.g. twoliter's.
        expected: PathBuf,
        /// The build under test, e.g. pint's.
        actual: PathBuf,
    },
    /// Build a checkout with both tools, in copies, and compare.
    Run {
        /// The project checkout; it is not modified.
        #[arg(long)]
        repo: PathBuf,
        #[arg(long)]
        twoliter: PathBuf,
        #[arg(long)]
        pint: PathBuf,
        /// `package:<name>`, `kit:<name>`, `variant:<name>`, or `repack:<variant>`. Repeatable;
        /// defaults to every kit.
        #[arg(long = "target")]
        targets: Vec<Target>,
        /// Where the copies are built; a temporary directory by default.
        #[arg(long)]
        work_dir: Option<PathBuf>,
        /// A Secure Boot signing profile directory (from `sbkeys/generate-local-sbkeys`),
        /// copied into both checkouts so both tools sign with the same keys.
        #[arg(long)]
        sbkeys_profile: Option<PathBuf>,
    },
}

fn main() -> ExitCode {
    let args = Args::parse();
    let result = match args.command {
        Cmd::Compare { expected, actual } => pint_diff::diff(&expected, &actual, &args.arch),
        Cmd::Run {
            repo,
            twoliter,
            pint,
            targets,
            work_dir,
            sbkeys_profile,
        } => (|| {
            let targets = if targets.is_empty() {
                default_targets(&repo)?
            } else {
                targets
            };
            let tmp = tempfile::tempdir()?;
            let work = work_dir.unwrap_or_else(|| tmp.path().to_path_buf());
            let tools = Tools {
                twoliter,
                pint,
                arch: args.arch.clone(),
                env: Vec::new(),
                sbkeys_profile,
            };
            build_and_diff(&repo, &work, &tools, &targets)
        })(),
    };
    match result {
        Ok(report) => {
            for line in &report.compared {
                println!("same: {line}");
            }
            for line in &report.skipped {
                println!("skipped: {line}");
            }
            for line in &report.differences {
                println!("DIFFERENT: {line}");
            }
            if !report.differences.is_empty() {
                ExitCode::FAILURE
            } else if report.compared.is_empty() {
                // A missing or empty `build/` compares nothing, which is no evidence of parity.
                eprintln!("Error: nothing was compared; are both builds there?");
                ExitCode::from(2)
            } else {
                ExitCode::SUCCESS
            }
        }
        Err(e) => {
            eprintln!("Error: {e:#}");
            ExitCode::from(2)
        }
    }
}
