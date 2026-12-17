//! The `pint` command line.

pub mod artifacts;
mod context;
pub mod export;
pub mod host;
pub mod publish;

use crate::load::{LoadOptions, SchemaVersion, load};
use crate::model::ValidateOptions;
use clap::{Parser, Subcommand, ValueEnum};
use context::create_context;
use edo::context::LockMode;
use snafu::{OptionExt, ResultExt, Snafu};
use std::collections::HashMap;
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Parser, Debug)]
#[command(name = "pint", version, about = "Bottlerocket build tool", long_about = None)]
pub struct Args {
    /// Log at debug level.
    #[arg(short, long, global = true)]
    pub debug: bool,
    /// Log at trace level.
    #[arg(short, long, global = true)]
    pub trace: bool,
    /// The edo configuration file.
    #[arg(short, long, global = true)]
    pub config: Option<PathBuf>,
    /// The edo storage directory; defaults to `<project>/.edo`, or `<project>/build/pint` for a
    /// legacy project.
    #[arg(short, long, global = true)]
    pub storage: Option<PathBuf>,
    /// The JSONL build-event log; `none` disables it. Defaults to `<storage>/events.jsonl`.
    #[arg(long, global = true, default_value = "default")]
    pub event_log: String,
    /// A `Twoliter.override.toml`-format file, applied after the project's own. Repeatable.
    #[arg(long = "override", value_name = "PATH", global = true)]
    pub overrides: Vec<PathBuf>,
    /// A vendor registry override. Repeatable.
    #[arg(long = "vendor", value_name = "NAME=REGISTRY", value_parser = parse_key_val, global = true)]
    pub vendors: Vec<(String, String)>,
    /// The target architecture; defaults to the host's.
    #[arg(long, global = true)]
    pub arch: Option<String>,
    /// The project root; defaults to the current directory.
    #[arg(long, global = true)]
    pub project: Option<PathBuf>,
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Build a package, kit, or variant.
    Build(Build),
    /// Fetch the sources of an address without building it.
    Fetch(Fetch),
    /// Copy what a build produced from edo storage into another layout.
    Export(Export),
    /// Resolve the SDK and external kits and write `edo.lock.json`, or `Twoliter.lock` for a
    /// legacy project.
    Update,
    /// Print the project model or the edo schema it lowers to.
    #[command(subcommand)]
    Debug(Debug),
    /// Publish builds: TUF repos, AMIs, SSM parameters, OVAs, and kits.
    Publish(Box<publish::Publish>),
    /// Predict the TPM PCR values of an AMI or a variant build.
    PredictPcrs(Box<host::PredictPcrs>),
    /// Check that an AMI reproduces from source.
    #[command(subcommand)]
    Repro(Box<host::Repro>),
    /// Run project checks.
    #[command(subcommand)]
    Check(Check),
    /// Create or validate the Boot Configuration initrd, `bootconfig.data`.
    #[command(subcommand)]
    BootConfig(host::BootConfig),
    /// Manage Secure Boot signing profiles.
    #[command(subcommand)]
    Sbkeys(host::Sbkeys),
    /// Remove stale artifacts from edo storage, and optionally twoliter's build outputs.
    Prune(host::Prune),
    /// Rewrite a legacy project as schema-version 3, in place.
    Migrate(Migrate),
    /// Run a multicall tool, as if invoked through a `<name> -> pint` symlink.
    #[command(hide = true)]
    Tool(Tool),
}

#[derive(Parser, Debug)]
pub struct Build {
    /// Also copy the build's artifacts into twoliter's `build/` layout (`pint export`).
    #[arg(long)]
    pub legacy_layout: bool,
    #[command(subcommand)]
    pub target: BuildTarget,
}

#[derive(Parser, Debug)]
pub struct Export {
    /// Copy into twoliter's layout: `build/rpms/`, `build/kits/`, `build/images/`, and
    /// `build/external-kits/`. The only layout so far, and required.
    #[arg(long, required = true)]
    pub legacy_layout: bool,
    #[command(subcommand)]
    pub target: BuildTarget,
}

#[derive(Subcommand, Debug, Clone)]
pub enum BuildTarget {
    /// Build a package's RPMs.
    Package(Target),
    /// Build a local kit.
    Kit(Target),
    /// Build a variant's images, migrations, and kmod kit.
    Variant(Target),
    /// Repack a variant's images, re-signing them with the current signing profile.
    Repack(RepackTarget),
}

impl BuildTarget {
    /// The name and arguments of the target.
    pub fn target(&self) -> &Target {
        match self {
            Self::Package(t) | Self::Kit(t) | Self::Variant(t) => t,
            Self::Repack(r) => &r.target,
        }
    }
}

#[derive(Parser, Debug, Clone)]
pub struct Target {
    pub name: String,
    /// An edo argument, `KEY=VALUE`. Repeatable.
    #[arg(long = "arg", short = 'a', value_parser = parse_key_val)]
    pub args: Vec<(String, String)>,
}

#[derive(Parser, Debug, Clone)]
pub struct RepackTarget {
    #[command(flatten)]
    pub target: Target,
    /// Repack the images in this directory, such as a twoliter-built
    /// `build/images/<arch>-<variant>/<version>`, instead of the variant's pint build.
    #[arg(long)]
    pub input_dir: Option<PathBuf>,
}

#[derive(Parser, Debug)]
pub struct Fetch {
    /// The address to fetch, e.g. `//packages/kernel-6.1`.
    #[arg(required_unless_present = "vendored")]
    pub addr: Option<String>,
    /// Also vendor the crates and Go modules of `sources/` into storage, so builds need no
    /// network for them (`fetch-vendored`).
    #[arg(long)]
    pub vendored: bool,
    /// An edo argument, `KEY=VALUE`. Repeatable.
    #[arg(long = "arg", short = 'a', value_parser = parse_key_val)]
    pub args: Vec<(String, String)>,
}

#[derive(Parser, Debug)]
pub struct Migrate {
    /// Print what would change, and check it, without changing anything.
    #[arg(long)]
    pub dry_run: bool,
    /// Migrate only this part; the rest stays legacy, in mixed mode.
    #[arg(long, value_enum)]
    pub only: Option<crate::migrate::Only>,
    /// Leave every `Cargo.toml` as it is; the directories it describes stay in mixed mode.
    #[arg(long)]
    pub keep_cargo: bool,
}

#[derive(Subcommand, Debug)]
pub enum Check {
    /// Validate the security advisories against the package specs; needs `rpmspec`.
    Advisories(host::CheckAdvisories),
    /// Check the licenses, bans, and sources of the `sources/` crates with `cargo deny`, in the
    /// SDK.
    Licenses(host::CheckLicenses),
    /// Check that `Release.toml`'s migrations and version transitions are consistent.
    Migrations,
}

#[derive(Subcommand, Debug)]
pub enum Debug {
    /// Print the validated project model as JSON.
    Model,
    /// Print the edo schema the project lowers to, with `edo.toml` overlays merged.
    Schema {
        #[arg(long, value_enum, default_value_t = Format::Toml)]
        format: Format,
    },
}

#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Toml,
    Json,
}

#[derive(Parser, Debug)]
#[command(disable_help_flag = true)]
pub struct Tool {
    /// The tool to run.
    pub name: String,
    /// Arguments passed to the tool.
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    pub args: Vec<OsString>,
}

#[derive(Debug, Snafu)]
#[snafu(visibility(pub(crate)))]
pub enum Error {
    #[snafu(display("unable to determine the current directory: {source}"))]
    CurrentDir { source: std::io::Error },

    #[snafu(display("invalid address '{addr}': {source}"))]
    Addr {
        addr: String,
        source: Box<edo::context::ContextError>,
    },

    #[snafu(display("the project has no {what} named `{name}`"))]
    Unknown { what: String, name: String },

    #[snafu(display("{message}"))]
    Arch { message: String },

    #[snafu(display("failed to serialize: {message}"))]
    Serialize { message: String },

    #[snafu(display("{source}"))]
    Edo {
        source: Box<edo::context::ContextError>,
    },

    #[snafu(display("failed to update the lock of {}: {message}", path.display()))]
    LegacyUpdate { path: PathBuf, message: String },

    #[snafu(display("failed to export into {}: {message}", path.display()))]
    Export { path: PathBuf, message: String },

    #[snafu(display("{message}"))]
    Host { message: String },

    /// `repro compare` ran, and the images differ; exit code [`EXIT_NOT_VERIFIED`].
    #[snafu(display("the rebuilt image does not reproduce the published one"))]
    NotVerified,
}

/// The exit code of a `repro compare` that ran but did not verify, as `reprosys compare`'s.
pub const EXIT_NOT_VERIFIED: u8 = reprosys::EXIT_NOT_VERIFIED;

/// Parses `KEY=VALUE`.
fn parse_key_val(s: &str) -> std::result::Result<(String, String), String> {
    s.split_once('=')
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .ok_or_else(|| format!("invalid KEY=value: no `=` found in `{s}`"))
}

impl Args {
    fn root(&self) -> crate::Result<PathBuf> {
        match &self.project {
            Some(p) => Ok(p.clone()),
            None => Ok(std::env::current_dir().context(CurrentDirSnafu)?),
        }
    }

    fn load_options(&self) -> LoadOptions {
        LoadOptions {
            overrides: self.overrides.clone(),
            vendors: self.vendors.clone(),
            read_only: false,
        }
    }
}

/// Runs the pint CLI. `args` includes argv0.
pub fn run<I, T>(args: I) -> ExitCode
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let args = match Args::try_parse_from(args) {
        Ok(args) => args,
        Err(err) => err.exit(),
    };
    if let Command::Tool(tool) = args.command {
        return run_tool(tool);
    }
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => {
            eprintln!("Error: failed to start the async runtime: {e}");
            return ExitCode::FAILURE;
        }
    };
    match runtime.block_on(run_command(&args)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(crate::Error::Cli {
            source: Error::NotVerified,
        }) => ExitCode::from(EXIT_NOT_VERIFIED),
        Err(e) => {
            eprintln!("Error: {}", snafu::Report::from_error(e));
            ExitCode::FAILURE
        }
    }
}

async fn run_command(args: &Args) -> crate::Result<()> {
    match &args.command {
        Command::Build(build) => {
            let Some((addrs, target)) = build_addr(args, &build.target)? else {
                return Ok(());
            };
            let (ctx, model) = create_context(
                args,
                &addrs.join(" "),
                target.args.clone(),
                LockMode::Locked,
            )
            .await?;
            for addr in &addrs {
                ctx.run(&parse_addr(addr)?)
                    .await
                    .map_err(Box::new)
                    .context(EdoSnafu)?;
            }
            if build.legacy_layout {
                let layout = export::LegacyLayout::new(&model.root);
                export::export(&ctx, &model, &build.target, &layout).await?;
            }
        }
        Command::Export(e) => {
            let Some((addrs, target)) = build_addr(args, &e.target)? else {
                return Ok(());
            };
            let (ctx, model) = create_context(
                args,
                &addrs.join(" "),
                target.args.clone(),
                LockMode::Locked,
            )
            .await?;
            let layout = export::LegacyLayout::new(&model.root);
            export::export(&ctx, &model, &e.target, &layout).await?;
        }
        Command::Fetch(fetch) => {
            let label = fetch.addr.as_deref().unwrap_or("<vendored>");
            let (ctx, _) =
                create_context(args, label, fetch.args.clone(), LockMode::Locked).await?;
            if let Some(at) = &fetch.addr {
                ctx.fetch(&parse_addr(at)?)
                    .await
                    .map_err(Box::new)
                    .context(EdoSnafu)?;
            }
            if fetch.vendored {
                for at in [
                    crate::lower::SOURCES_VENDOR,
                    crate::lower::SOURCES_GO_VENDOR,
                ] {
                    let addr = parse_addr(at)?;
                    if ctx.get_transform(&addr).is_some() {
                        ctx.run(&addr).await.map_err(Box::new).context(EdoSnafu)?;
                    }
                }
            }
        }
        Command::Update => match crate::load::probe(&args.root()?)? {
            SchemaVersion::V3 => {
                create_context(args, "<update>", Vec::new(), LockMode::Update).await?;
            }
            SchemaVersion::Legacy(_) => update_legacy(args).await?,
        },
        Command::Debug(Debug::Model) => {
            let project = load(&args.root()?, &args.load_options())?;
            warn(&project.warnings);
            project
                .model
                .validate(ValidateOptions {
                    require_lock: false,
                })
                .context(crate::error::ValidationSnafu)?;
            println!("{}", to_json(&project.model)?);
        }
        Command::Debug(Debug::Schema { format }) => {
            let lowered = context::schema(args, false, &[])?;
            warn(&lowered.warnings);
            let schema = lowered.schema;
            match format {
                Format::Json => println!("{}", to_json(&schema)?),
                Format::Toml => {
                    // TOML has no null; drop the unset optional fields.
                    let mut value =
                        serde_json::to_value(&schema).map_err(|e| Error::Serialize {
                            message: e.to_string(),
                        })?;
                    strip_nulls(&mut value);
                    print!(
                        "{}",
                        toml::to_string_pretty(&value).map_err(|e| Error::Serialize {
                            message: e.to_string(),
                        })?
                    )
                }
            }
        }
        Command::Publish(p) => publish::run(args, p).await?,
        Command::PredictPcrs(p) => host::predict_pcrs(args, p).await?,
        Command::Repro(r) => host::repro(args, r).await?,
        Command::Check(Check::Advisories(c)) => host::check_advisories(args, c)?,
        Command::Check(Check::Licenses(c)) => host::check_licenses(args, c).await?,
        Command::Check(Check::Migrations) => host::check_migrations(args)?,
        Command::BootConfig(b) => host::boot_config(args, b).await?,
        Command::Sbkeys(s) => host::sbkeys(args, s).await?,
        Command::Prune(p) => host::prune(args, p).await?,
        Command::Migrate(m) => {
            let root = args.root()?;
            let opts = crate::migrate::Options {
                dry_run: m.dry_run,
                only: m.only,
                keep_cargo: m.keep_cargo,
            };
            let plan = crate::migrate::migrate(&root, &opts)?;
            print!("{}", plan.describe());
            if m.dry_run {
                println!(
                    "dry run: the migrated project loads into the same model; nothing changed"
                );
            }
        }
        Command::Tool(_) => unreachable!("handled before the runtime starts"),
    }
    Ok(())
}

/// Writes `Twoliter.lock` with twoliter's own lock code, then checks that the project loads
/// against it. That code reads only `Twoliter.toml` and `Twoliter.override`, so `--vendor` and
/// `--override` are refused rather than silently ignored.
async fn update_legacy(args: &Args) -> crate::Result<()> {
    let root = args.root()?;
    let path = root.join(crate::load::TWOLITER_TOML);
    if !args.vendors.is_empty() || !args.overrides.is_empty() {
        return Err(Error::LegacyUpdate {
            path,
            message: "--vendor and --override do not apply to a legacy project's update, \
                      which resolves through Twoliter.toml and Twoliter.override; put the \
                      redirect in Twoliter.override"
                .to_string(),
        }
        .into());
    }
    let project =
        twoliter_project::Project::load(&path)
            .await
            .map_err(|e| Error::LegacyUpdate {
                path: path.clone(),
                message: format!("{e:#}"),
            })?;
    project
        .create_lock(&crate::source::OcilotResolver)
        .await
        .map_err(|e| Error::LegacyUpdate {
            path: path.clone(),
            message: format!("{e:#}"),
        })?;
    let lowered = context::schema(args, true, &[])?;
    warn(&lowered.warnings);
    Ok(())
}

/// Reports load warnings for the commands that do not set up logging.
fn warn(warnings: &[String]) {
    for warning in warnings {
        eprintln!("warning: {warning}");
    }
}

fn to_json(value: &impl serde::Serialize) -> crate::Result<String> {
    Ok(
        serde_json::to_string_pretty(value).map_err(|e| Error::Serialize {
            message: e.to_string(),
        })?,
    )
}

fn strip_nulls(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(map) => {
            map.retain(|_, v| !v.is_null());
            map.values_mut().for_each(strip_nulls);
        }
        serde_json::Value::Array(items) => items.iter_mut().for_each(strip_nulls),
        _ => {}
    }
}

fn parse_addr(addr: &str) -> crate::Result<edo::context::Addr> {
    Ok(edo::context::Addr::parse(addr)
        .map_err(Box::new)
        .context(AddrSnafu { addr })?)
}

/// The addresses `pint build` builds, in order, from the project model, or `None` for a variant
/// (or a repack of one) that does not support the target arch, which buildsys skips too. A
/// variant builds its images, migrations, and kmod kit, the outputs of twoliter's `variant`
/// stage.
fn build_addr<'a>(
    args: &Args,
    target: &'a BuildTarget,
) -> crate::Result<Option<(Vec<String>, &'a Target)>> {
    let project = load(&args.root()?, &args.load_options())?;
    let model = &project.model;
    let variant = |name: &str| {
        let variant = model.variants.get(name).context(UnknownSnafu {
            what: "variant",
            name,
        })?;
        supports_target_arch(args, variant)
    };
    Ok(Some(match target {
        BuildTarget::Package(t) => {
            model.packages.get(&t.name).context(UnknownSnafu {
                what: "package",
                name: &t.name,
            })?;
            (vec![crate::lower::package_addr(&t.name, None)], t)
        }
        BuildTarget::Kit(t) => {
            let kit = model.kits.get(&t.name).context(UnknownSnafu {
                what: "local kit",
                name: &t.name,
            })?;
            (vec![crate::lower::kit_addr(&kit.vendor, &kit.name)], t)
        }
        BuildTarget::Repack(r) => {
            let t = &r.target;
            if !variant(&t.name)? {
                return Ok(None);
            }
            (vec![crate::lower::variant_repack_addr(&t.name)], t)
        }
        BuildTarget::Variant(t) => {
            if !variant(&t.name)? {
                return Ok(None);
            }
            (
                vec![
                    crate::lower::variant_addr(&t.name),
                    crate::lower::variant_migrations_addr(&t.name),
                    crate::lower::variant_kmodkit_addr(&t.name),
                ],
                t,
            )
        }
    }))
}

/// Whether `variant` supports the target arch of `args`, warning when it does not, as buildsys
/// does before it skips building or repacking the variant.
fn supports_target_arch(args: &Args, variant: &crate::model::Variant) -> crate::Result<bool> {
    let vars: HashMap<String, String> = args
        .arch
        .iter()
        .map(|arch| (crate::transform::ARG_ARCH.to_string(), arch.clone()))
        .collect();
    let arch = crate::transform::target_arch(&vars).map_err(|e| Error::Arch {
        message: e.to_string(),
    })?;
    match &variant.manifest.supported_arches {
        Some(arches) if !arches.contains(&arch) => {
            let mut supported: Vec<String> = arches.iter().map(|a| a.to_string()).collect();
            supported.sort();
            eprintln!(
                "warning: skipping variant `{}`: {arch} is not one of its supported \
                 architectures ({})",
                variant.name,
                supported.join(", ")
            );
            Ok(false)
        }
        _ => Ok(true),
    }
}

fn run_tool(tool: Tool) -> ExitCode {
    match crate::tools::lookup(tool.name.as_ref()) {
        Some(t) => t.run(std::iter::once(OsString::from(t.name)).chain(tool.args)),
        None => {
            let known: Vec<&str> = crate::tools::all().iter().map(|t| t.name).collect();
            eprintln!(
                "Error: unknown tool '{}'; expected one of: {}",
                tool.name,
                known.join(", ")
            );
            ExitCode::from(2)
        }
    }
}

/// The variables handed to edo: the target's `-a` arguments, the arch, and the build id.
fn variables(
    args: &Args,
    extra: Vec<(String, String)>,
    root: &std::path::Path,
) -> HashMap<String, String> {
    let mut vars: HashMap<String, String> = HashMap::new();
    if let Some(arch) = &args.arch {
        vars.insert(crate::transform::ARG_ARCH.to_string(), arch.clone());
    }
    let git = |args: &[&str]| -> Option<String> {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(root)
            .output()
            .ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
            .filter(|s| !s.is_empty())
    };
    // The same commands twoliter's Makefile.toml uses for BUILDSYS_VERSION_BUILD{,_TIMESTAMP}.
    if let Some(id) = git(&[
        "describe",
        "--always",
        "--dirty",
        "--exclude",
        "*",
        "--abbrev=8",
    ]) {
        vars.insert(crate::transform::ARG_BUILD_ID.to_string(), id);
    }
    if let Some(ts) = git(&["show", "-s", "--format=%ct", "HEAD"]) {
        vars.insert(crate::transform::ARG_BUILD_ID_TIMESTAMP.to_string(), ts);
    }
    vars.extend(extra);
    vars
}

#[cfg(test)]
mod test {
    use super::*;

    fn parse(args: &[&str]) -> Args {
        Args::try_parse_from(std::iter::once("pint").chain(args.iter().copied())).unwrap()
    }

    #[test]
    fn parses_tool_with_hyphen_args() {
        let args = parse(&["tool", "ukisys", "--help", "-x"]);
        let Command::Tool(tool) = args.command else {
            panic!("expected tool");
        };
        assert_eq!(tool.name, "ukisys");
        assert_eq!(
            tool.args,
            vec![OsString::from("--help"), OsString::from("-x")]
        );
    }

    #[test]
    fn parses_build_with_args_and_globals() {
        let args = parse(&[
            "--arch",
            "aarch64",
            "build",
            "package",
            "kernel-6.1",
            "-a",
            "k=v",
            "--vendor",
            "bottlerocket=example.com/br",
            "--override",
            "o.toml",
        ]);
        assert_eq!(args.arch.as_deref(), Some("aarch64"));
        assert_eq!(
            args.vendors,
            vec![("bottlerocket".to_string(), "example.com/br".to_string())]
        );
        assert_eq!(args.overrides, vec![PathBuf::from("o.toml")]);
        let Command::Build(build) = args.command else {
            panic!("expected build");
        };
        let BuildTarget::Package(target) = build.target else {
            panic!("expected package");
        };
        assert_eq!(target.name, "kernel-6.1");
        assert_eq!(target.args, vec![("k".to_string(), "v".to_string())]);
    }

    /// A variant that does not support the target arch is skipped, built or repacked.
    #[test]
    fn unsupported_arches_are_skipped() {
        let (_dir, root) = crate::test_util::project_copy("local-kit");
        let manifest = root.join("variants/hello-ootb/Cargo.toml");
        let body = std::fs::read_to_string(&manifest).unwrap().replace(
            "[package.metadata.build-variant]\n",
            "[package.metadata.build-variant]\nsupported-arches = [\"x86_64\"]\n",
        );
        std::fs::write(&manifest, body).unwrap();
        let project = root.to_str().unwrap();
        for kind in ["variant", "repack"] {
            for (arch, built) in [("x86_64", true), ("aarch64", false)] {
                let args = parse(&[
                    "--project",
                    project,
                    "--arch",
                    arch,
                    "build",
                    kind,
                    "hello-ootb",
                ]);
                let Command::Build(build) = &args.command else {
                    panic!("expected build");
                };
                let addrs = build_addr(&args, &build.target).unwrap();
                assert_eq!(addrs.is_some(), built, "{kind} on {arch}");
            }
        }
    }

    #[test]
    fn parses_debug_and_update() {
        assert!(matches!(
            parse(&["debug", "schema", "--format", "json"]).command,
            Command::Debug(Debug::Schema {
                format: Format::Json
            })
        ));
        assert!(matches!(
            parse(&["debug", "model"]).command,
            Command::Debug(Debug::Model)
        ));
        assert!(matches!(parse(&["update"]).command, Command::Update));
        let Command::Export(export) =
            parse(&["export", "--legacy-layout", "kit", "core-kit"]).command
        else {
            panic!("expected export");
        };
        assert!(matches!(export.target, BuildTarget::Kit(_)));
        assert!(Args::try_parse_from(["pint", "export", "kit", "core-kit"]).is_err());
        let Command::Build(build) = parse(&["build", "--legacy-layout", "package", "p"]).command
        else {
            panic!("expected build");
        };
        assert!(build.legacy_layout);
        assert!(Args::try_parse_from(["pint", "build", "image", "x"]).is_err());
        let Command::Build(build) = parse(&[
            "build",
            "repack",
            "aws-dev",
            "--input-dir",
            "images",
            "-a",
            "k=v",
        ])
        .command
        else {
            panic!("expected build");
        };
        let BuildTarget::Repack(repack) = build.target else {
            panic!("expected repack");
        };
        assert_eq!(repack.input_dir, Some(PathBuf::from("images")));
        assert_eq!(repack.target.name, "aws-dev");
        assert_eq!(repack.target.args.len(), 1);
        assert!(Args::try_parse_from(["pint", "fetch", "//x", "-a", "novalue"]).is_err());
        assert!(Args::try_parse_from(["pint", "fetch"]).is_err());
        let Command::Fetch(fetch) = parse(&["fetch", "--vendored"]).command else {
            panic!("expected fetch");
        };
        assert!(fetch.vendored && fetch.addr.is_none());
    }
}
