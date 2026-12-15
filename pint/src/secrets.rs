//! The secrets that build containers receive (docs/pint/09): the module-signing key, the Secure
//! Boot keys (sbkeys), the EIF signing profile, and AWS credentials for KMS signing.
//!
//! Every secret is attached through edo, which mounts it read-only under `/run/secrets/` and
//! never stages it into the workspace. edo refuses mount targets inside the workspace, so the
//! scripts reach the secrets through symlinks that the transforms stage at the paths they read:
//! `sbkeys/<file>`, `eif/<file>`, `.aws/<file>`, and `.config/aws-kms-pkcs11/config.json`.
//!
//! Unique-ids get each secret's [`Secret::identity`]: its id and a fingerprint of public
//! material (a certificate hash, a KMS key id), never the secret bytes.

use edo::environment::{Attachment, Secret, SecretSource};
use pubsys_config::{EifSigningKey, InfraConfig};
use serde::{Deserialize, Serialize};
use sha2_0_11::{Digest, Sha256};
use snafu::{ResultExt, Snafu, ensure};
use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use zeroize::Zeroizing;

/// `ctx.args()` key: the sbkeys profile, a directory name under `<root>/sbkeys/`.
pub const ARG_SBKEYS_PROFILE: &str = "sbkeys-profile";
/// `ctx.args()` key: the `Infra.toml` that holds the EIF signing profile.
pub const ARG_INFRA_CONFIG: &str = "infra-config";
/// The environment variable twoliter reads the sbkeys profile from.
pub const SBKEYS_PROFILE_ENV: &str = "BUILDSYS_SBKEYS_PROFILE";
/// The environment variable `twoliter build --infra-toml` passes buildsys the infra config in.
pub const INFRA_CONFIG_ENV: &str = "PUBLISH_INFRA_CONFIG_PATH";
pub const DEFAULT_SBKEYS_PROFILE: &str = "local";
/// The element-config key that carries a transform's [`SigningConfig`]. It is outside the wire
/// config, so unique-ids depend on the secrets' identities, not on where the profile lives.
pub const SIGNING: &str = "signing";

/// Where edo mounts secrets that have no explicit target.
const SECRETS_DIR: &str = "/run/secrets";
/// The id of the module-signing key, and its file name under [`SECRETS_DIR`].
pub const MODULE_SIGNING_KEY_ID: &str = "module-signing-key.pem";

/// The sbkeys files `build.Dockerfile` mounts into `/root/sbkeys/`.
const SBKEYS_FILES: &[&str] = &[
    "PK.crt",
    "KEK.crt",
    "db.crt",
    "vendor.crt",
    "shim-sign.key",
    "shim-sign.crt",
    "code-sign.key",
    "code-sign.crt",
    "uki-sign.key",
    "uki-sign.crt",
    "config-sign.key",
    "efi-vars.json",
];
/// The aws-kms-pkcs11 config of an AWS-backed profile.
const KMS_SIGN_JSON: &str = "kms-sign.json";
/// The AWS credentials `imghelper` reads from `$HOME/.aws/<name>.env` for KMS signing.
const AWS_CREDENTIALS: &[&str] = &[
    "AWS_ACCESS_KEY_ID",
    "AWS_SECRET_ACCESS_KEY",
    "AWS_SESSION_TOKEN",
];
/// Credentials rotate without changing what they sign with, so they do not change ids.
const AWS_FINGERPRINT: &str = "env";

#[derive(Debug, Snafu)]
#[snafu(visibility(pub(crate)))]
pub enum Error {
    #[snafu(display("failed to generate the module-signing key: {message}"))]
    KeyGen { message: String },

    #[snafu(display("failed to read {}: {source}", path.display()))]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },

    #[snafu(display(
        "{} Secure Boot signing profile in {}: missing {}. Generate local keys with \
         `sbkeys/generate-local-sbkeys --sdk-image <sdk> --output-dir {}`, or select another \
         profile with `-a {ARG_SBKEYS_PROFILE}=<name>` or {SBKEYS_PROFILE_ENV}",
        if *incomplete { "Incomplete" } else { "No" },
        dir.display(),
        missing.join(", "),
        dir.display()
    ))]
    Profile {
        dir: PathBuf,
        missing: Vec<String>,
        incomplete: bool,
    },

    #[snafu(display("failed to load the infra config {}: {message}", path.display()))]
    Infra { path: PathBuf, message: String },

    #[snafu(display(
        "{} has no [eif] section while {} declares one; the lock predates EIF signing, so \
         regenerate it",
        lock.display(),
        toml.display()
    ))]
    StaleInfraLock { lock: PathBuf, toml: PathBuf },

    #[snafu(display("the EIF signing {what} {} is missing or empty", path.display()))]
    EifFile { what: &'static str, path: PathBuf },

    #[snafu(display("{} is not an OpenPGP key: {message}", path.display()))]
    OpenPgp { path: PathBuf, message: String },
}

pub type Result<T> = std::result::Result<T, Error>;

/// An ephemeral module-signing key: an RSA-4096 key and its self-signed certificate in one PEM,
/// the key first, as buildsys writes it. It exists only in this process's memory.
pub struct ModuleSigningKey {
    pem: Zeroizing<Vec<u8>>,
    cert_pem: String,
    fingerprint: String,
}

impl fmt::Debug for ModuleSigningKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ModuleSigningKey")
            .field("pem", &format_args!("<redacted {} bytes>", self.pem.len()))
            .field("fingerprint", &self.fingerprint)
            .finish()
    }
}

/// The kernel's `certs/default_x509.genkey` settings, as buildsys's `signing_key` uses them.
const MODULE_KEY_SUBJECT: &str = "Bottlerocket module signing key";
const MODULE_KEY_VALIDITY_DAYS: i64 = 36500;

impl ModuleSigningKey {
    fn generate() -> Result<Self> {
        let err = |e: rcgen::Error| Error::KeyGen {
            message: e.to_string(),
        };
        let key =
            rcgen::KeyPair::generate_rsa_for(&rcgen::PKCS_RSA_SHA512, rcgen::RsaKeySize::_4096)
                .map_err(err)?;
        let mut params = rcgen::CertificateParams::default();
        params.distinguished_name = rcgen::DistinguishedName::new();
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, MODULE_KEY_SUBJECT);
        let now = time::OffsetDateTime::now_utc();
        params.not_before = now;
        params.not_after = now + time::Duration::days(MODULE_KEY_VALIDITY_DAYS);
        // `basicConstraints=critical,CA:FALSE` with a subject key id, `keyUsage=digitalSignature`,
        // and `authorityKeyIdentifier=keyid`.
        params.is_ca = rcgen::IsCa::ExplicitNoCa;
        params.key_usages = vec![rcgen::KeyUsagePurpose::DigitalSignature];
        params.use_authority_key_identifier_extension = true;
        let cert = params.self_signed(&key).map_err(err)?;
        let key_pem = Zeroizing::new(key.serialize_pem());
        let cert_pem = cert.pem();
        let mut pem = Zeroizing::new(Vec::with_capacity(key_pem.len() + cert_pem.len()));
        pem.extend_from_slice(key_pem.as_bytes());
        pem.extend_from_slice(cert_pem.as_bytes());
        Ok(Self {
            pem,
            fingerprint: sha256_hex(cert.der()),
            cert_pem,
        })
    }

    /// The certificate, which is public.
    pub fn cert_pem(&self) -> &str {
        &self.cert_pem
    }

    /// The sha256 of the certificate's DER.
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    /// The key as a secret at `/run/secrets/module-signing-key.pem`, readable by the builder that
    /// runs `rpmbuild`.
    pub fn secret(&self) -> Secret {
        let mut secret = Secret::new(
            MODULE_SIGNING_KEY_ID,
            SecretSource::Bytes(self.pem.clone()),
            &self.fingerprint,
        );
        secret.mode = 0o444;
        secret
    }

    #[cfg(test)]
    pub(crate) fn pem(&self) -> &[u8] {
        &self.pem
    }
}

static MODULE_SIGNING_KEY: OnceLock<ModuleSigningKey> = OnceLock::new();

/// The module-signing key of this pint process, generated on first use. Every run has a new
/// key, so packages that sign their modules rebuild on every run, as with twoliter.
pub fn module_signing_key() -> Result<&'static ModuleSigningKey> {
    if let Some(key) = MODULE_SIGNING_KEY.get() {
        return Ok(key);
    }
    let key = ModuleSigningKey::generate()?;
    // A concurrent caller may have won; either key is fine as long as everyone uses the winner.
    let _ = MODULE_SIGNING_KEY.set(key);
    Ok(MODULE_SIGNING_KEY.get().expect("set above"))
}

/// Where a build's signing material comes from, resolved once while lowering.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub struct SigningConfig {
    /// `<root>/sbkeys/<profile>`.
    pub sbkeys_dir: PathBuf,
    /// The `Infra.toml` with the EIF signing profile; it need not exist.
    pub infra_config: PathBuf,
}

impl SigningConfig {
    /// The profile from the `sbkeys-profile` argument, else `BUILDSYS_SBKEYS_PROFILE`, else
    /// `local`; the infra config from the `infra-config` argument, else
    /// `PUBLISH_INFRA_CONFIG_PATH`, else `<root>/Infra.toml`.
    pub fn resolve(root: &Path, args: &HashMap<String, String>) -> Self {
        Self::resolve_with(root, args, |var| std::env::var(var).ok())
    }

    fn resolve_with(
        root: &Path,
        args: &HashMap<String, String>,
        env: impl Fn(&str) -> Option<String>,
    ) -> Self {
        let setting = |arg: &str, var: &str| {
            args.get(arg)
                .cloned()
                .or_else(|| env(var))
                .filter(|v| !v.is_empty())
        };
        let profile = setting(ARG_SBKEYS_PROFILE, SBKEYS_PROFILE_ENV)
            .unwrap_or_else(|| DEFAULT_SBKEYS_PROFILE.to_string());
        let infra_config = setting(ARG_INFRA_CONFIG, INFRA_CONFIG_ENV)
            .map(|p| root.join(p))
            .unwrap_or_else(|| root.join("Infra.toml"));
        Self {
            sbkeys_dir: root.join("sbkeys").join(profile),
            infra_config,
        }
    }

    /// Whether a build that signs with `signing` calls AWS KMS, which needs the network: the
    /// sbkeys profile is AWS-backed, or the build signs EIFs and the EIF signing key is in KMS.
    pub fn uses_kms(&self, signing: ImageSigning) -> bool {
        is_non_empty_file(&self.sbkeys_dir.join(KMS_SIGN_JSON))
            || (signing.eif
                && matches!(
                    self.eif().ok().flatten().map(|eif| eif.signing_key),
                    Some(EifSigningKey::kms { .. })
                ))
    }

    /// The `[eif]` section of the infra config, with its paths resolved against the config's
    /// directory, or `None` without one. Follows buildsys's `eif_signing_args`, stale-lock guard
    /// included.
    fn eif(&self) -> Result<Option<pubsys_config::EifConfig>> {
        let path = &self.infra_config;
        let infra = InfraConfig::from_path_or_lock(path, true).map_err(|e| Error::Infra {
            path: path.clone(),
            message: e.to_string(),
        })?;
        let Some(mut eif) = infra.eif else {
            detect_stale_infra_lock(path)?;
            return Ok(None);
        };
        let base = path.parent().unwrap_or(Path::new("/"));
        eif.signing_cert = base.join(&eif.signing_cert);
        if let EifSigningKey::file { path } = &mut eif.signing_key {
            *path = base.join(&*path);
        }
        Ok(Some(eif))
    }
}

/// Fails when `Infra.lock` was loaded without an `[eif]` section while `Infra.toml` declares
/// one: a lock that predates EIF signing would otherwise turn it off silently.
fn detect_stale_infra_lock(infra: &Path) -> Result<()> {
    let Ok(lock) = InfraConfig::compute_lock_path(infra) else {
        return Ok(());
    };
    if !lock.exists() {
        return Ok(());
    }
    let Ok(text) = std::fs::read_to_string(infra) else {
        return Ok(());
    };
    let has_eif = toml::from_str::<toml::Value>(&text)
        .ok()
        .and_then(|v| v.get("eif").cloned())
        .is_some();
    ensure!(
        !has_eif,
        StaleInfraLockSnafu {
            lock,
            toml: infra.to_path_buf()
        }
    );
    Ok(())
}

/// What an image transform signs with.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ImageSigning {
    /// Secure Boot or UKI signing: the sbkeys profile must be complete.
    pub require_sbkeys: bool,
    /// UKI images need the `uki-sign` identity instead of shim and code signing.
    pub uki: bool,
    /// The build makes or re-signs EIFs, which read the `[eif]` profile.
    pub eif: bool,
}

/// A secret, and the workspace-relative symlinks that point at it.
#[derive(Debug, Clone)]
pub struct Mounted {
    pub secret: Secret,
    pub links: Vec<PathBuf>,
}

/// The secrets of one transform, in a fixed order.
#[derive(Debug, Clone, Default)]
pub struct SecretSet {
    items: Vec<Mounted>,
}

impl SecretSet {
    pub fn push(&mut self, secret: Secret, links: Vec<PathBuf>) {
        self.items.push(Mounted { secret, links });
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// The identities that go into the unique-id, sorted.
    pub fn identities(&self) -> Vec<String> {
        let mut ids: Vec<String> = self.items.iter().map(|m| m.secret.identity()).collect();
        ids.sort();
        ids
    }

    pub fn attachments(&self) -> Vec<Attachment> {
        self.items
            .iter()
            .map(|m| Attachment::Secret(m.secret.clone()))
            .collect()
    }

    /// Each symlink to stage and the secret path it points at.
    pub fn links(&self) -> Vec<(PathBuf, PathBuf)> {
        self.items
            .iter()
            .flat_map(|m| m.links.iter().map(|l| (l.clone(), m.secret.target())))
            .collect()
    }
}

/// The secrets an image build (`variant-image`, `repack`) receives.
pub fn image_secrets(cfg: &SigningConfig, signing: ImageSigning) -> Result<SecretSet> {
    let mut set = SecretSet::default();
    let dir = &cfg.sbkeys_dir;
    if signing.require_sbkeys {
        check_profile(dir, signing.uki)?;
    }
    if dir.is_dir() {
        sbkeys(&mut set, dir)?;
    }
    if signing.eif
        && let Some(eif) = cfg.eif()?
    {
        eif_secrets(&mut set, &eif)?;
    }
    if cfg.uses_kms(signing) {
        for var in AWS_CREDENTIALS {
            if let Ok(value) = std::env::var(var)
                && !value.is_empty()
            {
                let id = format!("{}.env", var.to_lowercase().replace('_', "-"));
                let mut secret = Secret::new(
                    &id,
                    SecretSource::Bytes(Zeroizing::new(value.into_bytes())),
                    AWS_FINGERPRINT,
                );
                secret.target = Some(Path::new(SECRETS_DIR).join("aws").join(&id));
                set.push(secret, vec![Path::new(".aws").join(&id)]);
            }
        }
    }
    Ok(set)
}

/// Fails unless `dir` holds a complete signing profile: a local one with keys and
/// certificates, or an AWS one with `kms-sign.json`. Ported from `[tasks.build-sbkeys]`.
pub fn check_profile(dir: &Path, uki: bool) -> Result<()> {
    let has = |f: &str| is_non_empty_file(&dir.join(f));
    let (signing, required): (&[&str], &[&str]) = if uki {
        (
            &["uki-sign.key", "uki-sign.crt"],
            &[
                "PK.crt",
                "KEK.crt",
                "db.crt",
                "efi-vars.json",
                "efi-vars.aws",
            ],
        )
    } else {
        (
            &[
                "shim-sign.key",
                "shim-sign.crt",
                "code-sign.key",
                "code-sign.crt",
            ],
            &[
                "PK.crt",
                "KEK.crt",
                "db.crt",
                "vendor.crt",
                "config-sign.key",
                "efi-vars.json",
                "efi-vars.aws",
            ],
        )
    };
    let mut missing = Vec::new();
    let mut found = 0;
    if signing.iter().all(|f| has(f)) || has(KMS_SIGN_JSON) {
        found += 1;
    } else {
        let absent: Vec<&str> = signing.iter().copied().filter(|f| !has(f)).collect();
        found += usize::from(absent.len() < signing.len());
        missing.push(format!("{} (or {KMS_SIGN_JSON})", absent.join(", ")));
    }
    for f in required {
        if has(f) {
            found += 1;
        } else {
            missing.push((*f).to_string());
        }
    }
    ensure!(
        missing.is_empty(),
        ProfileSnafu {
            dir,
            missing,
            incomplete: found > 0,
        }
    );
    Ok(())
}

/// Mounts the profile's files at `/run/secrets/sbkeys/`, linked from `sbkeys/`, and
/// `kms-sign.json` linked from where `aws-kms-pkcs11` reads its config, as `build.Dockerfile`
/// mounts them.
fn sbkeys(set: &mut SecretSet, dir: &Path) -> Result<()> {
    let present: Vec<&str> = SBKEYS_FILES
        .iter()
        .chain([&KMS_SIGN_JSON])
        .copied()
        .filter(|f| dir.join(f).is_file())
        .collect();
    let mut public = Sha256::new();
    for f in present.iter().filter(|f| !f.ends_with(".key")) {
        public.update(f.as_bytes());
        public.update([0]);
        public.update(file_sha256(&dir.join(f))?.as_bytes());
    }
    let public = hex::encode(public.finalize());
    for f in present {
        let path = dir.join(f);
        let fingerprint = match f.strip_suffix(".key") {
            // `config-sign.key` is a GPG key without a certificate, so it is identified by its
            // own public key.
            Some("config-sign") => openpgp_fingerprint(&path)?,
            // A key changes with its certificate. A key that lacks one, in an incomplete
            // profile, is identified by the profile's public files.
            Some(stem) => {
                let crt = dir.join(format!("{stem}.crt"));
                if crt.is_file() {
                    file_sha256(&crt)?
                } else {
                    format!("profile:{public}")
                }
            }
            None => file_sha256(&path)?,
        };
        let mut secret = Secret::new(
            if f == KMS_SIGN_JSON {
                f.to_string()
            } else {
                format!("sbkeys-{f}")
            },
            SecretSource::File(path),
            fingerprint,
        );
        secret.target = Some(Path::new(SECRETS_DIR).join("sbkeys").join(f));
        let link = if f == KMS_SIGN_JSON {
            PathBuf::from(".config/aws-kms-pkcs11/config.json")
        } else {
            Path::new("sbkeys").join(f)
        };
        set.push(secret, vec![link]);
    }
    Ok(())
}

/// The `[eif]` signing profile at `/run/secrets/eif/`, linked from `eif/`, where
/// `eif-sign-helper` reads it.
fn eif_secrets(set: &mut SecretSet, eif: &pubsys_config::EifConfig) -> Result<()> {
    ensure!(
        is_non_empty_file(&eif.signing_cert),
        EifFileSnafu {
            what: "certificate",
            path: &eif.signing_cert
        }
    );
    let cert_sha = file_sha256(&eif.signing_cert)?;
    let target = |name: &str| Path::new(SECRETS_DIR).join("eif").join(name);
    let link = |name: &str| vec![Path::new("eif").join(name)];
    let mut cert = Secret::new(
        "eif-signing.crt",
        SecretSource::File(eif.signing_cert.clone()),
        &cert_sha,
    );
    cert.target = Some(target("signing.crt"));
    set.push(cert, link("signing.crt"));
    match &eif.signing_key {
        EifSigningKey::file { path } => {
            ensure!(is_non_empty_file(path), EifFileSnafu { what: "key", path });
            let mut key = Secret::new(
                "eif-signing.key",
                SecretSource::File(path.clone()),
                &cert_sha,
            );
            key.target = Some(target("signing.key"));
            set.push(key, link("signing.key"));
        }
        EifSigningKey::kms { key_id, region } => {
            let mut values = vec![("kms-key-id", key_id.clone())];
            values.extend(region.clone().map(|r| ("kms-region", r)));
            for (name, value) in values {
                let mut secret = Secret::new(
                    format!("eif-{name}"),
                    SecretSource::Bytes(Zeroizing::new(value.clone().into_bytes())),
                    format!("{cert_sha}:{value}"),
                );
                secret.target = Some(target(name));
                set.push(secret, link(name));
            }
        }
    }
    Ok(())
}

/// The fingerprint of the OpenPGP key file at `path`, armored or binary: the sha256 of the
/// public parts of its key packets, so a different key changes it while its secret material
/// is never hashed. Secret and public packets of one key fingerprint alike.
fn openpgp_fingerprint(path: &Path) -> Result<String> {
    let body = Zeroizing::new(std::fs::read(path).context(ReadSnafu { path })?);
    let fail = |message: &str| Error::OpenPgp {
        path: path.to_path_buf(),
        message: message.to_string(),
    };
    let binary = dearmor(&body).ok_or_else(|| fail("invalid ASCII armor"))?;
    let keys = openpgp_public_keys(&binary).ok_or_else(|| fail("malformed key packets"))?;
    if keys.is_empty() {
        return Err(fail("no key packets"));
    }
    let mut hash = Sha256::new();
    for (tag, public) in keys {
        hash.update([tag]);
        hash.update((public.len() as u64).to_be_bytes());
        hash.update(public);
    }
    Ok(format!("openpgp:{}", hex::encode(hash.finalize())))
}

/// The binary packets of an OpenPGP file: the base64 body of ASCII armor (RFC 9580 §6.2),
/// or the file itself when it is not armored.
fn dearmor(body: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
    let Ok(text) = std::str::from_utf8(body) else {
        return Some(Zeroizing::new(body.to_vec()));
    };
    let mut lines = text.lines().map(str::trim);
    if !lines.any(|l| l.starts_with("-----BEGIN PGP ")) {
        return Some(Zeroizing::new(body.to_vec()));
    }
    // Armor headers end at the first blank line; the data ends at the checksum or footer.
    let data: Zeroizing<String> = Zeroizing::new(
        lines
            .skip_while(|l| !l.is_empty())
            .skip(1)
            .take_while(|l| !l.starts_with('=') && !l.starts_with("-----"))
            .collect(),
    );
    use base64::Engine;
    base64::engine::general_purpose::STANDARD
        .decode(data.as_bytes())
        .ok()
        .map(Zeroizing::new)
}

/// Every key packet in `packets` as its public-key tag and the public part of its body, or
/// `None` when the packets are malformed.
fn openpgp_public_keys(packets: &[u8]) -> Option<Vec<(u8, &[u8])>> {
    const SECRET_KEY: u8 = 5;
    const PUBLIC_KEY: u8 = 6;
    const SECRET_SUBKEY: u8 = 7;
    const PUBLIC_SUBKEY: u8 = 14;
    let mut c = Cursor(packets);
    let mut keys = Vec::new();
    while !c.0.is_empty() {
        let ctb = c.u8()?;
        if ctb & 0x80 == 0 {
            return None;
        }
        let (tag, len) = if ctb & 0x40 != 0 {
            let len = match c.u8()? {
                o @ 0..=191 => usize::from(o),
                o @ 192..=223 => (usize::from(o - 192) << 8) + c.be(1)? + 192,
                255 => c.be(4)?,
                // Partial body lengths are not allowed for key packets.
                _ => return None,
            };
            (ctb & 0x3f, len)
        } else {
            let len = match ctb & 3 {
                0 => c.be(1)?,
                1 => c.be(2)?,
                2 => c.be(4)?,
                _ => c.0.len(),
            };
            ((ctb >> 2) & 0x0f, len)
        };
        let body = c.take(len)?;
        let tag = match tag {
            SECRET_KEY | PUBLIC_KEY => PUBLIC_KEY,
            SECRET_SUBKEY | PUBLIC_SUBKEY => PUBLIC_SUBKEY,
            _ => continue,
        };
        keys.push((tag, openpgp_public_part(body)?));
    }
    Some(keys)
}

/// The public-key fields at the start of a key packet's body (RFC 9580 §5.5.2): what a secret
/// key packet shares with its public one.
fn openpgp_public_part(body: &[u8]) -> Option<&[u8]> {
    let mut c = Cursor(body);
    match c.u8()? {
        // Creation time, validity days, then an RSA key.
        2 | 3 => {
            c.take(6)?;
            if !matches!(c.u8()?, 1..=3) {
                return None;
            }
            c.mpis(2)?;
        }
        4 => {
            c.take(4)?;
            match c.u8()? {
                1..=3 => c.mpis(2)?,
                16 | 20 => c.mpis(3)?,
                17 => c.mpis(4)?,
                // ECDH: curve OID, point, KDF parameters.
                18 => {
                    c.prefixed()?;
                    c.mpis(1)?;
                    c.prefixed()?;
                }
                // ECDSA and EdDSA (legacy): curve OID, point.
                19 | 22 => {
                    c.prefixed()?;
                    c.mpis(1)?;
                }
                25 | 27 => drop(c.take(32)?),
                26 => drop(c.take(56)?),
                28 => drop(c.take(57)?),
                _ => return None,
            }
        }
        // Creation time, algorithm, and the length of the key material.
        5 | 6 => {
            c.take(5)?;
            let len = c.be(4)?;
            c.take(len)?;
        }
        _ => return None,
    }
    Some(&body[..body.len() - c.0.len()])
}

/// A reader over OpenPGP packet data whose reads fail, rather than panic, past its end.
struct Cursor<'a>(&'a [u8]);

impl<'a> Cursor<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(head)
    }

    fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|b| b[0])
    }

    /// A big-endian number of `n` octets.
    fn be(&mut self, n: usize) -> Option<usize> {
        let bytes = self.take(n)?;
        Some(bytes.iter().fold(0, |acc, &b| acc << 8 | usize::from(b)))
    }

    /// `n` multiprecision integers: a bit count, then the bytes that hold it.
    fn mpis(&mut self, n: usize) -> Option<()> {
        for _ in 0..n {
            let bits = self.be(2)?;
            self.take(bits.div_ceil(8))?;
        }
        Some(())
    }

    /// A field with a one-octet length: a curve OID or KDF parameters.
    fn prefixed(&mut self) -> Option<()> {
        let len = self.be(1)?;
        self.take(len).map(drop)
    }
}

fn is_non_empty_file(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() > 0)
}

fn file_sha256(path: &Path) -> Result<String> {
    let body = std::fs::read(path).context(ReadSnafu { path })?;
    Ok(sha256_hex(&body))
}

fn sha256_hex(body: &[u8]) -> String {
    hex::encode(Sha256::digest(body))
}

#[cfg(test)]
mod test {
    use super::*;
    use std::process::Command;

    fn write(dir: &Path, files: &[&str]) {
        std::fs::create_dir_all(dir).unwrap();
        for f in files {
            let body = if *f == "config-sign.key" {
                openpgp_secret_key(&[0xc1, 0x05], b"secret")
            } else {
                format!("contents of {f}\n").into_bytes()
            };
            std::fs::write(dir.join(f), body).unwrap();
        }
    }

    /// A v4 RSA secret-key packet with modulus `n`, exponent 65537, and `secret` as its
    /// unprotected secret material.
    fn openpgp_secret_key(n: &[u8], secret: &[u8]) -> Vec<u8> {
        let mpi = |x: &[u8]| {
            let bits = x.len() * 8 - x[0].leading_zeros() as usize;
            [&(bits as u16).to_be_bytes()[..], x].concat()
        };
        let mut body = vec![4, 0x65, 0x00, 0x00, 0x00, 1];
        body.extend(mpi(n));
        body.extend(mpi(&[1, 0, 1]));
        body.push(0);
        body.extend_from_slice(secret);
        [&[0xc5, body.len() as u8][..], &body].concat()
    }

    const LOCAL: &[&str] = &[
        "PK.crt",
        "KEK.crt",
        "db.crt",
        "vendor.crt",
        "shim-sign.key",
        "shim-sign.crt",
        "code-sign.key",
        "code-sign.crt",
        "config-sign.key",
        "efi-vars.json",
        "efi-vars.aws",
    ];

    #[test]
    fn module_key_is_a_kernel_signing_cert() {
        let key = module_signing_key().unwrap();
        assert!(
            std::ptr::eq(key, module_signing_key().unwrap()),
            "one key per process"
        );
        let pem = std::str::from_utf8(key.pem()).unwrap();
        let begin_key = pem.find("-----BEGIN PRIVATE KEY-----").unwrap();
        let begin_cert = pem.find("-----BEGIN CERTIFICATE-----").unwrap();
        assert!(
            begin_key < begin_cert,
            "the key comes first, as buildsys writes it"
        );

        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("cert.pem");
        std::fs::write(&path, key.cert_pem()).unwrap();
        let out = Command::new("openssl")
            .args(["x509", "-noout", "-text", "-in"])
            .arg(&path)
            .output()
            .expect("openssl is installed");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let text = String::from_utf8(out.stdout).unwrap();
        for expected in [
            "CN=Bottlerocket module signing key",
            "sha512WithRSAEncryption",
            "Public-Key: (4096 bit)",
            "X509v3 Basic Constraints: critical",
            "CA:FALSE",
            "X509v3 Key Usage",
            "Digital Signature",
            "X509v3 Subject Key Identifier",
            "X509v3 Authority Key Identifier",
        ] {
            assert!(text.contains(expected), "missing {expected:?} in\n{text}");
        }
        let fp = Command::new("openssl")
            .args(["x509", "-noout", "-fingerprint", "-sha256", "-in"])
            .arg(&path)
            .output()
            .unwrap();
        let fp = String::from_utf8(fp.stdout)
            .unwrap()
            .to_lowercase()
            .replace(':', "");
        assert!(fp.contains(key.fingerprint()), "{fp}");
    }

    #[test]
    fn module_key_stays_out_of_ids_and_debug() {
        let key = module_signing_key().unwrap();
        let secret = key.secret();
        let pem = std::str::from_utf8(key.pem()).unwrap();
        let body: String = pem
            .lines()
            .skip(1)
            .take_while(|l| !l.starts_with("-----"))
            .collect();
        let sample = &body[..64];
        for text in [format!("{key:?}"), format!("{secret:?}"), secret.identity()] {
            assert!(!text.contains(sample), "key material in {text}");
            assert!(!text.contains("PRIVATE KEY"), "key material in {text}");
        }
        assert_eq!(
            secret.identity(),
            format!("{MODULE_SIGNING_KEY_ID}:{}", key.fingerprint())
        );
        assert_eq!(secret.mode, 0o444);
        assert_eq!(
            secret.target(),
            Path::new("/run/secrets/module-signing-key.pem")
        );
    }

    #[test]
    fn profile_check_matches_build_sbkeys() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("local");
        let err = check_profile(&dir, false).unwrap_err().to_string();
        assert!(err.starts_with("No Secure Boot signing profile"), "{err}");
        assert!(err.contains("generate-local-sbkeys"), "{err}");

        write(&dir, &["PK.crt", "shim-sign.key"]);
        let err = check_profile(&dir, false).unwrap_err().to_string();
        assert!(err.starts_with("Incomplete"), "{err}");
        for f in ["shim-sign.crt", "code-sign.key", "KEK.crt", "efi-vars.aws"] {
            assert!(err.contains(f), "{f} not reported missing: {err}");
        }
        assert!(!err.contains("PK.crt"), "{err}");

        write(&dir, LOCAL);
        check_profile(&dir, false).unwrap();
        let err = check_profile(&dir, true).unwrap_err().to_string();
        assert!(err.contains("uki-sign.key"), "{err}");
        write(&dir, &["uki-sign.key", "uki-sign.crt"]);
        check_profile(&dir, true).unwrap();

        let aws = tmp.path().join("aws");
        write(
            &aws,
            &[
                "PK.crt",
                "KEK.crt",
                "db.crt",
                "vendor.crt",
                "config-sign.key",
                "efi-vars.json",
                "efi-vars.aws",
                KMS_SIGN_JSON,
            ],
        );
        check_profile(&aws, false).unwrap();
        check_profile(&aws, true).unwrap();
    }

    fn signing(tmp: &Path) -> SigningConfig {
        SigningConfig {
            sbkeys_dir: tmp.join("sbkeys/local"),
            infra_config: tmp.join("Infra.toml"),
        }
    }

    #[test]
    fn sbkeys_mount_under_run_secrets_with_workspace_links() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = signing(tmp.path());
        write(&cfg.sbkeys_dir, LOCAL);
        let set = image_secrets(
            &cfg,
            ImageSigning {
                require_sbkeys: true,
                ..Default::default()
            },
        )
        .unwrap();
        let links = set.links();
        assert!(links.contains(&(
            PathBuf::from("sbkeys/db.crt"),
            PathBuf::from("/run/secrets/sbkeys/db.crt")
        )));
        // Only the files build.Dockerfile mounts.
        assert!(!links.iter().any(|(l, _)| l.ends_with("efi-vars.aws")));
        assert!(!cfg.uses_kms(ImageSigning::default()));

        // A key is identified by its certificate, never by its own bytes.
        let shim_crt = file_sha256(&cfg.sbkeys_dir.join("shim-sign.crt")).unwrap();
        let shim_key = file_sha256(&cfg.sbkeys_dir.join("shim-sign.key")).unwrap();
        let ids = set.identities();
        assert!(ids.contains(&format!("sbkeys-shim-sign.key:{shim_crt}")));
        assert!(!ids.iter().any(|id| id.contains(&shim_key)));
        let config_key = file_sha256(&cfg.sbkeys_dir.join("config-sign.key")).unwrap();
        assert!(!ids.iter().any(|id| id.contains(&config_key)));

        // Rotating a certificate changes the identities.
        std::fs::write(cfg.sbkeys_dir.join("db.crt"), "rotated").unwrap();
        let rotated = image_secrets(&cfg, ImageSigning::default()).unwrap();
        assert_ne!(rotated.identities(), ids);

        // So does rotating the GPG key alone.
        let config_id = |set: &SecretSet| {
            set.identities()
                .into_iter()
                .find(|id| id.starts_with("sbkeys-config-sign.key:"))
                .unwrap()
        };
        std::fs::write(
            cfg.sbkeys_dir.join("config-sign.key"),
            openpgp_secret_key(&[0xc3, 0x07], b"secret"),
        )
        .unwrap();
        let regenerated = image_secrets(&cfg, ImageSigning::default()).unwrap();
        assert_ne!(config_id(&regenerated), config_id(&rotated));
    }

    #[test]
    fn openpgp_keys_are_fingerprinted_by_their_public_part() {
        let tmp = tempfile::tempdir().unwrap();
        let fingerprint = |name: &str, body: &[u8]| {
            let path = tmp.path().join(name);
            std::fs::write(&path, body).unwrap();
            openpgp_fingerprint(&path)
        };
        let key = openpgp_secret_key(&[0xc1, 0x05], b"secret one");
        let a = fingerprint("a", &key).unwrap();
        assert!(a.starts_with("openpgp:"), "{a}");
        // The secret material is not part of it; the public key is.
        assert_eq!(
            fingerprint("b", &openpgp_secret_key(&[0xc1, 0x05], b"secret two")).unwrap(),
            a
        );
        assert_ne!(
            fingerprint("c", &openpgp_secret_key(&[0xc1, 0x07], b"secret one")).unwrap(),
            a
        );
        // The public key packet alone fingerprints the same.
        let mut public = key[..key.len() - b"secret one".len() - 1].to_vec();
        public[0] = 0xc6;
        public[1] = (public.len() - 2) as u8;
        assert_eq!(fingerprint("d", &public).unwrap(), a);
        // As does the armored key, as `gpg --armor --export-secret-keys` writes it.
        let armored = {
            use base64::Engine;
            format!(
                "-----BEGIN PGP PRIVATE KEY BLOCK-----\nComment: test\n\n{}\n=AAAA\n\
                 -----END PGP PRIVATE KEY BLOCK-----\n",
                base64::engine::general_purpose::STANDARD.encode(&key)
            )
        };
        assert_eq!(fingerprint("e", armored.as_bytes()).unwrap(), a);
        for bad in [&b""[..], b"not a key", &key[..key.len() - 12]] {
            let err = fingerprint("f", bad).unwrap_err();
            assert!(matches!(err, Error::OpenPgp { .. }), "{err}");
        }
    }

    #[test]
    fn missing_optional_profile_mounts_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let set = image_secrets(&signing(tmp.path()), ImageSigning::default()).unwrap();
        assert!(set.is_empty());
        let err = image_secrets(
            &signing(tmp.path()),
            ImageSigning {
                require_sbkeys: true,
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(matches!(err, Error::Profile { .. }), "{err}");
    }

    #[test]
    fn kms_profile_links_the_pkcs11_config() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = signing(tmp.path());
        write(&cfg.sbkeys_dir, &[KMS_SIGN_JSON, "PK.crt"]);
        assert!(cfg.uses_kms(ImageSigning::default()));
        let set = image_secrets(&cfg, ImageSigning::default()).unwrap();
        assert!(set.links().contains(&(
            PathBuf::from(".config/aws-kms-pkcs11/config.json"),
            PathBuf::from("/run/secrets/sbkeys/kms-sign.json")
        )));
    }

    #[test]
    fn eif_profile_follows_infra_toml() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = signing(tmp.path());
        std::fs::write(tmp.path().join("eif.crt"), "cert").unwrap();
        std::fs::write(tmp.path().join("eif.key"), "key").unwrap();
        std::fs::write(
            &cfg.infra_config,
            "[eif]\nsigning_cert = \"eif.crt\"\n[eif.signing_key.file]\npath = \"eif.key\"\n",
        )
        .unwrap();
        let eif = ImageSigning {
            eif: true,
            ..Default::default()
        };
        let set = image_secrets(&cfg, eif).unwrap();
        let links = set.links();
        assert!(links.contains(&(
            PathBuf::from("eif/signing.key"),
            PathBuf::from("/run/secrets/eif/signing.key")
        )));
        assert!(!cfg.uses_kms(eif));
        // Images that sign no EIF do not get the profile.
        assert!(
            image_secrets(&cfg, ImageSigning::default())
                .unwrap()
                .is_empty()
        );

        std::fs::write(
            &cfg.infra_config,
            "[eif]\nsigning_cert = \"eif.crt\"\n[eif.signing_key.kms]\n\
             key_id = \"alias/eif\"\nregion = \"us-west-2\"\n",
        )
        .unwrap();
        assert!(cfg.uses_kms(eif));
        // A KMS key for EIFs does not put builds that sign no EIF on the network.
        assert!(!cfg.uses_kms(ImageSigning::default()));
        let set = image_secrets(&cfg, eif).unwrap();
        let ids = set.identities().join(" ");
        assert!(
            ids.contains("alias/eif") && ids.contains("us-west-2"),
            "{ids}"
        );

        std::fs::remove_file(tmp.path().join("eif.crt")).unwrap();
        let err = image_secrets(&cfg, eif).unwrap_err().to_string();
        assert!(err.contains("certificate"), "{err}");
    }

    #[test]
    fn stale_infra_lock_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = signing(tmp.path());
        std::fs::write(
            &cfg.infra_config,
            "[eif]\nsigning_cert = \"eif.crt\"\n[eif.signing_key.file]\npath = \"eif.key\"\n",
        )
        .unwrap();
        std::fs::write(tmp.path().join("Infra.lock"), "{}\n").unwrap();
        let err = image_secrets(
            &cfg,
            ImageSigning {
                eif: true,
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(matches!(err, Error::StaleInfraLock { .. }), "{err}");
    }

    #[test]
    fn profile_resolution_order() {
        let root = Path::new("/project");
        let args = HashMap::from([(ARG_SBKEYS_PROFILE.to_string(), "prod".to_string())]);
        let cfg = SigningConfig::resolve(root, &args);
        assert_eq!(cfg.sbkeys_dir, Path::new("/project/sbkeys/prod"));
        assert_eq!(cfg.infra_config, Path::new("/project/Infra.toml"));
        let args = HashMap::from([(ARG_INFRA_CONFIG.to_string(), "/etc/Infra.toml".to_string())]);
        assert_eq!(
            SigningConfig::resolve(root, &args).infra_config,
            Path::new("/etc/Infra.toml")
        );

        // `twoliter build --infra-toml` passes the config in the environment.
        let env = |var: &str| (var == INFRA_CONFIG_ENV).then(|| "/ci/Infra.toml".to_string());
        let from_env = SigningConfig::resolve_with(root, &HashMap::new(), env);
        assert_eq!(from_env.infra_config, Path::new("/ci/Infra.toml"));
        assert_eq!(
            SigningConfig::resolve_with(root, &args, env).infra_config,
            Path::new("/etc/Infra.toml"),
            "the argument comes first"
        );
        let unset = SigningConfig::resolve_with(root, &HashMap::new(), |_| Some(String::new()));
        assert_eq!(unset.infra_config, Path::new("/project/Infra.toml"));
        assert_eq!(unset.sbkeys_dir, Path::new("/project/sbkeys/local"));
    }
}
