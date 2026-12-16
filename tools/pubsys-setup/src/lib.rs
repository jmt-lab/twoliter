/*!
`pubsys setup` helps you get started with the credentials you need to make Bottlerocket images and
the repos you use to update them.  Specifically, it can create a new key and role, or download an
existing role.
*/

use aws_lc_rs::encoding::{AsDer, Pkcs8V1Der};
use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::rsa::{KeySize, PrivateDecryptingKey};
use base64::{engine::general_purpose::STANDARD as BASE64, Engine};
use clap::Parser;
use jiff::{SignedDuration, Timestamp};
use log::{debug, info, trace, warn};
use pubsys_config::{InfraConfig, SigningKeyConfig};
use sha2::{Digest, Sha512};
use simplelog::{Config as LogConfig, LevelFilter, SimpleLogger};
use snafu::{ensure, OptionExt, ResultExt};
use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use std::io::Write;
use std::num::NonZeroU64;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use tempfile::NamedTempFile;
use tough::editor::signed::SignedRole;
use tough::key_source::{KeySource, LocalKeySource};
use tough::schema::decoded::{Decoded, Hex};
use tough::schema::key::Key;
use tough::schema::{KeyHolder, RoleKeys, RoleType, Root};
use tough::sign::{parse_keypair, Sign};
use tough_kms::{KmsKeySource, KmsSigningAlgorithm};
use tough_ssm::SsmKeySource;

pub use error::Error;

/// The TUF spec version written to a new root role, as `tuftool root init` did.
const SPEC_VERSION: &str = "1.0.0";

/// How long a generated root role is valid, as `tuftool root expire '<path>' 'in 52 weeks'` did.
const ROOT_LIFETIME: SignedDuration = SignedDuration::from_hours(52 * 7 * 24);

/// Every role of a generated root role; each gets the one key, with threshold 1.
const ROLES: [RoleType; 4] = [
    RoleType::Root,
    RoleType::Snapshot,
    RoleType::Targets,
    RoleType::Timestamp,
];

/// Helps you get started with credentials to make Bottlerocket images and repos.
#[derive(Debug, Parser)]
struct Args {
    #[arg(global = true, long, default_value = "INFO")]
    /// How much detail to log; from least to most: ERROR, WARN, INFO, DEBUG, TRACE
    log_level: LevelFilter,

    #[arg(long)]
    /// Path to Infra.toml
    infra_config_path: PathBuf,

    #[command(flatten)]
    setup: SetupArgs,
}

/// The inputs to [`setup`], besides the Infra.toml path.
#[derive(Debug, Clone, clap::Args)]
pub struct SetupArgs {
    #[arg(long)]
    /// Use this named repo infrastructure from Infra.toml
    pub repo: String,

    #[arg(long)]
    /// Path to root.json
    pub root_role_path: PathBuf,

    #[arg(long)]
    /// If we have to generate a local key, store it here
    pub default_key_path: PathBuf,

    #[arg(long)]
    /// Allow setup to continue if we have a root role but no key for it
    pub allow_missing_key: bool,
}

/// Main entry point for pubsys-setup.
fn run_args<I, T>(args: I) -> Result<()>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    // Parse and store the args passed to the program
    let args = Args::try_parse_from(args).unwrap_or_else(|e| e.exit());

    // SimpleLogger will send errors to stderr and anything less to stdout.
    SimpleLogger::init(args.log_level, LogConfig::default()).context(error::LoggerSnafu)?;

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context(error::RuntimeSnafu)?;
    runtime.block_on(setup(&args.infra_config_path, &args.setup))
}

/// Makes sure the repo named in `args` has a root role and a signing key.
///
/// It downloads the root role from Infra.toml when one is configured, uses the local files when
/// they exist, and otherwise generates a root role (and, without a configured key, a local RSA
/// key) that expires in 52 weeks. An existing root role is never overwritten.
///
/// This neither installs a logger nor builds a runtime: it must run inside a tokio runtime.
pub async fn setup(infra_config_path: &Path, args: &SetupArgs) -> Result<()> {
    setup_at(infra_config_path, args, Timestamp::now()).await
}

/// [`setup`] with an injected clock, for deterministic expiry.
async fn setup_at(infra_config_path: &Path, args: &SetupArgs, now: Timestamp) -> Result<()> {
    // Make /roles and /keys directories, if they don't exist, so we can write generated files.
    let role_dir = args.root_role_path.parent().context(error::PathSnafu {
        path: &args.root_role_path,
        thing: "root role",
    })?;
    let key_dir = args.default_key_path.parent().context(error::PathSnafu {
        path: &args.default_key_path,
        thing: "key",
    })?;
    fs::create_dir_all(role_dir).context(error::MkdirSnafu { path: role_dir })?;
    fs::create_dir_all(key_dir).context(error::MkdirSnafu { path: key_dir })?;

    // Main branching logic for deciding whether to create role/key, use what we have, or error.
    match find_root_role_and_key(infra_config_path, args).await? {
        (Some(_root_role_path), Some(_key)) => Ok(()),
        (Some(_root_role_path), None) => {
            ensure!(
                args.allow_missing_key,
                error::MissingKeySnafu {
                    repo: args.repo.clone()
                }
            );
            Ok(())
        }
        // User is missing something, so we generate at least a root.json and maybe a key.
        (None, maybe_key) => {
            if maybe_key.is_some() {
                info!("Didn't find root role in Infra.toml, generating...");
            } else {
                info!("Didn't find root role or signing key in Infra.toml, generating...");
            }

            let temp_root_role =
                NamedTempFile::new_in(role_dir).context(error::TempFileCreateSnafu {
                    purpose: "root role",
                })?;

            let key_source: Box<dyn KeySource> = if let Some(key) = maybe_key {
                // If the user has a key, add it to each role. It is only resolved here, where it
                // signs: an existing root role needs no usable key source.
                key_source(&key, &args.repo)?
            } else {
                // If the user has no key, build one and add it to each role.
                let pem = generate_rsa_key()?;
                let key_source = LocalKeySource {
                    path: args.default_key_path.clone(),
                };
                let key = parse_keypair(pem.as_bytes())
                    .context(error::KeyPairParseSnafu)?
                    .tuf_key();
                let key_id = hex::encode(key.key_id().context(error::KeyIdSnafu)?);
                key_source
                    .write(&pem, &key_id)
                    .await
                    .map_err(|source| error::Error::WriteKey {
                        path: args.default_key_path.clone(),
                        source,
                    })?;
                warn!(
                    "Created a key at {} - note that for production use, you should \
                     use a key stored in a trusted service like KMS or SSM",
                    args.default_key_path.display()
                );
                Box::new(key_source)
            };

            let signed_root = sign_new_root(now, key_source).await?;
            temp_root_role
                .as_file()
                .write_all(signed_root.buffer())
                .context(error::WriteFileSnafu {
                    path: temp_root_role.path(),
                })?;

            temp_root_role
                .persist_noclobber(&args.root_role_path)
                .context(error::TempFilePersistSnafu {
                    path: &args.root_role_path,
                })?;

            warn!(
                "Created a root role at {} - note that for production use, you should create \
                    a role with a shorter expiration and higher thresholds",
                args.root_role_path.display()
            );

            // Root role files don't need to be secret.
            fs::set_permissions(&args.root_role_path, fs::Permissions::from_mode(0o644)).context(
                error::SetModeSnafu {
                    path: &args.root_role_path,
                },
            )?;

            Ok(())
        }
    }
}

/// Builds the unsigned root role tuftool built: version 1, consistent snapshots, `key` in every
/// role with threshold 1, expiring [`ROOT_LIFETIME`] after `now` (rounded down to the second).
fn new_root(now: Timestamp, key: Key) -> Result<Root> {
    let key_id: Decoded<Hex> = key.key_id().context(error::KeyIdSnafu)?;
    let expires =
        Timestamp::from_second((now + ROOT_LIFETIME).as_second()).context(error::TimestampSnafu)?;
    Ok(Root {
        spec_version: SPEC_VERSION.to_owned(),
        consistent_snapshot: true,
        version: NonZeroU64::MIN,
        expires,
        keys: HashMap::from([(key_id.clone(), key)]),
        roles: ROLES
            .into_iter()
            .map(|role| {
                let keys = RoleKeys {
                    keyids: vec![key_id.clone()],
                    threshold: NonZeroU64::MIN,
                    _extra: HashMap::new(),
                };
                (role, keys)
            })
            .collect(),
        _extra: HashMap::new(),
    })
}

/// Builds a new root role for the key in `key_source` and signs it with that key.
async fn sign_new_root(now: Timestamp, key_source: Box<dyn KeySource>) -> Result<SignedRole<Root>> {
    let key = key_source
        .as_sign()
        .await
        .map_err(|source| error::Error::KeySource { source })?
        .tuf_key();
    let root = new_root(now, key)?;
    let keys = [key_source];
    SignedRole::new(
        root.clone(),
        &KeyHolder::Root(root),
        &keys,
        &SystemRandom::new(),
    )
    .await
    .context(error::SignRootSnafu)
}

/// Generates a 2048-bit RSA key as PKCS#8 PEM, like `tuftool root gen-rsa-key`.
fn generate_rsa_key() -> Result<String> {
    let private_key =
        PrivateDecryptingKey::generate(KeySize::Rsa2048).context(error::RsaKeyGenerateSnafu)?;
    let der = AsDer::<Pkcs8V1Der<'_>>::as_der(&private_key).context(error::RsaKeyGenerateSnafu)?;
    let base64 = BASE64.encode(der.as_ref());
    let lines: Vec<&str> = base64
        .as_bytes()
        .chunks(64)
        .map(|c| std::str::from_utf8(c).expect("base64 is ASCII"))
        .collect();
    Ok(format!(
        "-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----\n",
        lines.join("\n")
    ))
}

/// The key source for a signing key from Infra.toml, as tuftool resolved its URL form.
fn key_source(config: &SigningKeyConfig, repo: &str) -> Result<Box<dyn KeySource>> {
    Ok(match config {
        SigningKeyConfig::file { path } => Box::new(LocalKeySource { path: path.clone() }),
        SigningKeyConfig::kms { key_id, .. } => Box::new(KmsKeySource {
            profile: None,
            key_id: key_id
                .as_deref()
                .unwrap_or_default()
                .trim_start_matches('/')
                .to_owned(),
            client: None,
            signing_algorithm: KmsSigningAlgorithm::RsassaPssSha256,
        }),
        SigningKeyConfig::ssm { parameter } => Box::new(SsmKeySource {
            profile: None,
            parameter_name: if parameter.starts_with('/') {
                parameter.clone()
            } else {
                format!("/{parameter}")
            },
            key_id: None,
        }),
        SigningKeyConfig::env { .. } => {
            return error::UnsupportedSigningKeySnafu { repo }.fail();
        }
    })
}

/// Fetches a root role by URL; `file` URLs are read from disk.
async fn fetch_root_role(url: &url::Url) -> Result<String> {
    if url.scheme() == "file" {
        // reqwest won't fetch a file URL, so just read the file.
        let path = url
            .to_file_path()
            .ok()
            .with_context(|| error::UrlToFileSnafu { url: url.clone() })?;
        return fs::read_to_string(&path).context(error::ReadFileSnafu { path: &path });
    }
    reqwest::get(url.clone())
        .await
        .with_context(|_| error::GetUrlSnafu { url: url.clone() })?
        .text()
        .await
        .with_context(|_| error::GetUrlSnafu { url: url.clone() })
}

/// Searches Infra.toml and expected local paths for a root role and key for the requested repo.
///
/// A local key is returned as a `file` key config.
async fn find_root_role_and_key<'a>(
    infra_config_path: &Path,
    args: &'a SetupArgs,
) -> Result<(Option<&'a PathBuf>, Option<SigningKeyConfig>)> {
    let (mut root_role_path, mut key) = (None, None);

    if InfraConfig::lock_or_infra_config_exists(infra_config_path).context(error::ConfigSnafu)? {
        let infra_config =
            InfraConfig::from_path_or_lock(infra_config_path, false).context(error::ConfigSnafu)?;
        trace!("Parsed infra config: {infra_config:?}");

        // Check whether the user has the relevant repo defined in their Infra.toml.
        if let Some(repo_config) = infra_config
            .repo
            .as_ref()
            .and_then(|repo_section| repo_section.get(&args.repo))
        {
            // If they have a root role URL and checksum defined, we can download it.
            if let (Some(url), Some(sha512)) =
                (&repo_config.root_role_url, &repo_config.root_role_sha512)
            {
                // If it's already been downloaded, just confirm the checksum.
                if args.root_role_path.exists() {
                    let root_role_data =
                        fs::read_to_string(&args.root_role_path).context(error::ReadFileSnafu {
                            path: &args.root_role_path,
                        })?;
                    let mut d = Sha512::new();
                    d.update(&root_role_data);
                    let digest = hex::encode(d.finalize());

                    ensure!(
                        &digest == sha512,
                        error::HashSnafu {
                            expected: sha512,
                            got: digest,
                            thing: args.root_role_path.to_string_lossy()
                        }
                    );
                    debug!(
                        "Using existing downloaded root role at {}",
                        args.root_role_path.display()
                    );
                } else {
                    // Download the root role by URL and verify its checksum before writing it.
                    let root_role_data = fetch_root_role(url).await?;

                    let mut d = Sha512::new();
                    d.update(&root_role_data);
                    let digest = hex::encode(d.finalize());

                    ensure!(
                        &digest == sha512,
                        error::HashSnafu {
                            expected: sha512,
                            got: digest,
                            thing: url.to_string()
                        }
                    );

                    // Write root role to expected path on disk.
                    fs::write(&args.root_role_path, &root_role_data).context(
                        error::WriteFileSnafu {
                            path: &args.root_role_path,
                        },
                    )?;
                    debug!("Downloaded root role to {}", args.root_role_path.display());
                }

                root_role_path = Some(&args.root_role_path);
            } else if repo_config.root_role_url.is_some() || repo_config.root_role_sha512.is_some()
            {
                // Must specify both URL and checksum.
                error::RootRoleConfigSnafu.fail()?;
            }

            if let Some(key_config) = &repo_config.signing_keys {
                key = Some(key_config.clone());
            }
        } else {
            info!(
                "No repo config in '{}' - using local roles/keys",
                infra_config_path.display()
            );
        }
    } else {
        info!(
            "No infra config at '{}' - using local roles/keys",
            infra_config_path.display()
        );
    }

    // If they don't have an Infra.toml or didn't define a root role / key there, check for them in
    // expected local paths.
    if root_role_path.is_none() && args.root_role_path.exists() {
        root_role_path = Some(&args.root_role_path);
    }
    if key.is_none() && args.default_key_path.exists() {
        key = Some(SigningKeyConfig::file {
            path: args.default_key_path.clone(),
        });
    }

    Ok((root_role_path, key))
}

/// Runs pubsys-setup with the given command line (including the program name).
///
/// Errors are printed to stderr with their `Display` representation and give exit code 1; clap
/// handles `--help` and usage errors itself. This builds a multi-threaded tokio runtime, so it must
/// not be called from within a runtime; call [`setup`] there instead.
pub fn run<I, T>(args: I) -> ExitCode
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    match run_args(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

mod error {
    use snafu::Snafu;
    use std::io;
    use std::path::PathBuf;
    use url::Url;

    /// An error from [`setup`](crate::setup) or the pubsys-setup CLI.
    #[derive(Debug, Snafu)]
    #[snafu(visibility(pub(super)))]
    pub enum Error {
        #[snafu(display("Error reading config: {}", source))]
        Config { source: pubsys_config::Error },

        #[snafu(display("Failed to fetch URL '{}': {}", url, source))]
        GetUrl { url: Url, source: reqwest::Error },

        #[snafu(display("Hash mismatch for '{}', got {} but expected {}", thing, got, expected))]
        Hash {
            expected: String,
            got: String,
            thing: String,
        },

        #[snafu(display("Failed to compute key ID: {}", source))]
        KeyId { source: tough::schema::Error },

        #[snafu(display("Failed to parse generated key: {}", source))]
        KeyPairParse {
            #[snafu(source(from(tough::error::Error, Box::new)))]
            source: Box<tough::error::Error>,
        },

        #[snafu(display("Failed to load signing key: {}", source))]
        KeySource {
            source: Box<dyn std::error::Error + Send + Sync + 'static>,
        },

        #[snafu(display("Logger setup error: {}", source))]
        Logger { source: log::SetLoggerError },

        #[snafu(display("'{}' repo has root role but no key.  You wouldn't be able to update a repo without the matching key.  To continue, pass '-e ALLOW_MISSING_KEY=true'", repo))]
        MissingKey { repo: String },

        #[snafu(display("Failed to create '{}': {}", path.display(), source))]
        Mkdir { path: PathBuf, source: io::Error },

        #[snafu(display("Invalid path '{}' for {}", path.display(), thing))]
        Path { path: PathBuf, thing: String },

        #[snafu(display("Failed to read '{}': {}", path.display(), source))]
        ReadFile { path: PathBuf, source: io::Error },

        #[snafu(display(
            "Must specify both URL and SHA512 of root role in Infra.toml, found only one"
        ))]
        RootRoleConfig,

        #[snafu(display("Failed to generate RSA key"))]
        RsaKeyGenerate {
            source: aws_lc_rs::error::Unspecified,
        },

        #[snafu(display("Failed to create async runtime: {}", source))]
        Runtime { source: io::Error },

        #[snafu(display("Failed to sign root role: {}", source))]
        SignRoot {
            #[snafu(source(from(tough::error::Error, Box::new)))]
            source: Box<tough::error::Error>,
        },

        #[snafu(display("Failed to set permissions on {}: {}", path.display(), source))]
        SetMode { path: PathBuf, source: io::Error },

        #[snafu(display("Failed to create temp file for {}: {}", purpose, source))]
        TempFileCreate { purpose: String, source: io::Error },

        #[snafu(display("Failed to move temp file to {}: {}", path.display(), source))]
        TempFilePersist {
            path: PathBuf,
            source: tempfile::PersistError,
        },

        #[snafu(display("Root role expiry out of range: {}", source))]
        Timestamp { source: jiff::Error },

        #[snafu(display(
            "Signing key for repo '{}' must be a file, KMS, or SSM key to set up a root role",
            repo
        ))]
        UnsupportedSigningKey { repo: String },

        #[snafu(display("URL not valid as a path: {}", url))]
        UrlToFile { url: Url },

        #[snafu(display("Failed to write '{}': {}", path.display(), source))]
        WriteFile { path: PathBuf, source: io::Error },

        #[snafu(display("Failed to write key to '{}': {}", path.display(), source))]
        WriteKey {
            path: PathBuf,
            source: Box<dyn std::error::Error + Send + Sync + 'static>,
        },
    }
}

/// The result of [`setup`].
pub type Result<T> = std::result::Result<T, error::Error>;

#[cfg(test)]
mod test {
    use super::*;
    use serde::Serialize;
    use tough::schema::Signed;

    const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures");

    /// The expiry `tests/fixtures/root.json` was generated with (`tuftool root expire`).
    const FIXTURE_EXPIRES: &str = "2027-12-15T00:00:00Z";

    fn canonical(value: &serde_json::Value) -> Vec<u8> {
        let mut buf = Vec::new();
        let mut ser =
            serde_json::Serializer::with_formatter(&mut buf, olpc_cjson::CanonicalFormatter::new());
        value.serialize(&mut ser).unwrap();
        buf
    }

    fn json(path: &Path) -> serde_json::Value {
        serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
    }

    fn signed_root(path: &Path) -> Signed<Root> {
        serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
    }

    fn args(dir: &Path) -> SetupArgs {
        SetupArgs {
            repo: "default".to_string(),
            root_role_path: dir.join("roles/root.json"),
            default_key_path: dir.join("keys/default-key.pem"),
            allow_missing_key: false,
        }
    }

    /// With the fixture key, the root role matches the one tuftool built: RSA-PSS signatures are
    /// randomized, so the canonical `signed` section and the key IDs are compared, and the
    /// signature is verified.
    #[tokio::test]
    async fn matches_tuftool_fixture() {
        let dir = tempfile::tempdir().unwrap();
        let args = args(dir.path());
        fs::create_dir_all(args.default_key_path.parent().unwrap()).unwrap();
        fs::copy(Path::new(FIXTURES).join("key.pem"), &args.default_key_path).unwrap();
        // Sub-second precision is dropped, as tuftool did.
        let expires: Timestamp = FIXTURE_EXPIRES.parse().unwrap();
        let now = expires - ROOT_LIFETIME + SignedDuration::from_millis(500);

        setup_at(&dir.path().join("Infra.toml"), &args, now)
            .await
            .unwrap();

        let fixture_path = Path::new(FIXTURES).join("root.json");
        let (ours, theirs) = (json(&args.root_role_path), json(&fixture_path));
        assert_eq!(
            String::from_utf8(canonical(&ours["signed"])).unwrap(),
            String::from_utf8(canonical(&theirs["signed"])).unwrap()
        );
        let key_ids = |v: &serde_json::Value| -> Vec<serde_json::Value> {
            let signatures = v["signatures"].as_array().unwrap();
            signatures.iter().map(|s| s["keyid"].clone()).collect()
        };
        assert_eq!(key_ids(&ours), key_ids(&theirs));

        let root = signed_root(&args.root_role_path);
        root.signed.verify_role(&root).unwrap();
        let mode = fs::metadata(&args.root_role_path)
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o644);
    }

    /// Without any key, setup generates one, signs the root role with it, and leaves both alone
    /// on the next run.
    #[tokio::test]
    async fn generates_key_and_root() {
        let dir = tempfile::tempdir().unwrap();
        let args = args(dir.path());
        let infra = dir.path().join("Infra.toml");
        let now = Timestamp::now();
        setup_at(&infra, &args, now).await.unwrap();

        let root = signed_root(&args.root_role_path);
        root.signed.verify_role(&root).unwrap();
        let key = parse_keypair(&fs::read(&args.default_key_path).unwrap())
            .unwrap()
            .tuf_key();
        let key_id = key.key_id().unwrap();
        assert_eq!(root.signed.keys.get(&key_id), Some(&key));
        for role in ROLES {
            assert_eq!(root.signed.roles[&role].keyids, vec![key_id.clone()]);
            assert_eq!(root.signed.roles[&role].threshold, NonZeroU64::MIN);
        }
        assert_eq!(
            root.signed.expires.as_second(),
            (now + ROOT_LIFETIME).as_second()
        );

        let (root_before, key_before) = (
            fs::read(&args.root_role_path).unwrap(),
            fs::read(&args.default_key_path).unwrap(),
        );
        setup_at(&infra, &args, now).await.unwrap();
        assert_eq!(fs::read(&args.root_role_path).unwrap(), root_before);
        assert_eq!(fs::read(&args.default_key_path).unwrap(), key_before);
    }

    /// A root role without its key is refused unless `allow_missing_key` is set.
    #[tokio::test]
    async fn missing_key() {
        let dir = tempfile::tempdir().unwrap();
        let mut args = args(dir.path());
        let infra = dir.path().join("Infra.toml");
        fs::create_dir_all(args.root_role_path.parent().unwrap()).unwrap();
        fs::copy(Path::new(FIXTURES).join("root.json"), &args.root_role_path).unwrap();

        let err = setup_at(&infra, &args, Timestamp::now()).await.unwrap_err();
        assert!(matches!(err, Error::MissingKey { .. }), "{err}");
        args.allow_missing_key = true;
        setup_at(&infra, &args, Timestamp::now()).await.unwrap();
    }

    /// An `env` signing key cannot sign a new root role, but it does not stop setup when the root
    /// role comes from Infra.toml.
    #[tokio::test]
    async fn env_key_with_existing_root() {
        let dir = tempfile::tempdir().unwrap();
        let args = args(dir.path());
        let infra = dir.path().join("Infra.toml");
        let fixture = Path::new(FIXTURES).join("root.json");
        let sha512 = hex::encode(Sha512::digest(fs::read(&fixture).unwrap()));
        let url = url::Url::from_file_path(&fixture).unwrap();
        fs::write(
            &infra,
            format!(
                "[repo.default]\nroot_role_url = \"{url}\"\nroot_role_sha512 = \"{sha512}\"\n\
                 signing_keys = {{ env = {{ var_name = \"PUBSYS_TEST_KEY\" }} }}\n"
            ),
        )
        .unwrap();

        setup_at(&infra, &args, Timestamp::now()).await.unwrap();
        assert_eq!(
            fs::read(&args.root_role_path).unwrap(),
            fs::read(&fixture).unwrap()
        );

        fs::remove_file(&args.root_role_path).unwrap();
        let no_root = dir.path().join("NoRoot.toml");
        fs::write(
            &no_root,
            "[repo.default]\nsigning_keys = { env = { var_name = \"PUBSYS_TEST_KEY\" } }\n",
        )
        .unwrap();
        let err = setup_at(&no_root, &args, Timestamp::now())
            .await
            .unwrap_err();
        assert!(matches!(err, Error::UnsupportedSigningKey { .. }), "{err}");
    }
}
