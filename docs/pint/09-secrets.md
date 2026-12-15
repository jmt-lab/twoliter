# Secrets in build containers

## Current behavior (twoliter)

- **Module-signing key:** passed to the `rpmbuild` stage as a BuildKit secret mount
  (`--mount=type=secret,id=module-signing-key.pem,target=/run/secrets/module-signing-key.pem`).
  Packages with `module-signing = true` add `--define "cross_sign_kernel_modules 1"`.
- **Secure boot keys (sbkeys):** produced by `cargo make build-sbkeys` or fetched from AWS
  (ACM PCA / KMS / SSM) by `buildsys/src/signing_key.rs`. They are mounted into the image build
  stages and used by `rpm2img`, `img2img`, and `eif-sign-helper`.
- **Socket passing:** `pipesys` passes file descriptors for bypass/output sockets. These are not
  secrets, and they are retired with edo's `Vfs`.

## Decision (D4)

Add first-class secret support to edo's container environment. pint does not work around edo.

## Proposed edo feature (upstream request)

The full specification is [14-edo-secrets](14-edo-secrets.md). Summary:

```rust
/// A value made available to a transform's environment without entering
/// its unique-id or any stored artifact.
pub struct Secret {
    pub id: String,            // stable name, e.g. "module-signing-key.pem"
    pub source: SecretSource,  // File(PathBuf) | Env(String) | Bytes(Zeroizing<Vec<u8>>)
    pub target: PathBuf,       // mount path in the container, e.g. /run/secrets/<id>
    pub mode: u32,             // default 0o400
}
```

Requirements:

1. **Mounted, never staged.** Secrets are bind-mounted from a host tmpfs, or passed as an
   in-memory file. They are never copied into the environment's working tree, and never appear
   in artifacts, logs, or shell-on-failure snapshots.
2. **Not part of the unique-id.** A transform declares the *identity* of the secret (its id plus
   a caller-provided fingerprint, such as a key ARN or public certificate hash). That identity
   goes into the unique-id; the secret bytes do not. Rotating to a different key changes the
   fingerprint and therefore the id.
3. **Scoped per transform.** A transform only receives the secrets it declares.
4. **Cache policy.** Artifacts built with secrets can be uploaded to a shared build cache only
   when the project opts in. As shipped, edo marks such artifacts `built-with-secrets` and
   uploads them only with `[storage] allow-secret-built-artifacts = true`.

edo shipped this in the rev pint pins (`eb3a490`): `Attachment::Secret` with
`SecretSource::{File, Bytes}` (no `Env`; pint reads the environment itself), `Secret::identity()`,
and a private tmpfs store for in-memory values. edo refuses secret and mount targets that overlap
the workspace or `/tmp`.

## pint side (`pint::secrets`)

- **Module-signing key.** pint generates it in-process on first use (`rcgen` on `aws-lc-rs`) and
  keeps it in memory for the life of the process: RSA-4096 with a self-signed certificate with
  the kernel's `x509.genkey` settings (`CN = Bottlerocket module signing key`, sha512,
  `basicConstraints=critical,CA:FALSE`, `keyUsage=digitalSignature`, subject and authority key
  ids, 36500 days), key then certificate in one PEM, as buildsys's `with-signing-key` writes it.
  The `rpm` transform of a package with `module-signing` declares it as the in-memory secret
  `module-signing-key.pem` at `/run/secrets/module-signing-key.pem`, mode `0444` (rpmbuild runs as
  the builder), fingerprinted by the sha256 of the certificate. Every run has a new key, so these
  packages and their dependents rebuild on every run, as with twoliter. (buildsys runs the SDK's
  `openssl` in a container instead; pint cannot capture a container's stdout through edo, and does
  not reuse `buildsys::signing_key`.) A standalone `pint export` runs in a new process with a new
  key, so it cannot find module-signed builds; use `pint build --legacy-layout`.
- **sbkeys.** The profile is the `sbkeys-profile` argument (`-a sbkeys-profile=<name>`), else
  `BUILDSYS_SBKEYS_PROFILE`, else `local`, under `<root>/sbkeys/`. Lowering resolves it and puts it
  in the element config of `variant-image` and `variant-repack`, outside the wire config. The
  files `build.Dockerfile` mounts are attached at `/run/secrets/sbkeys/<file>`. A variant with
  `uefi-secure-boot` or `image-format = "uki"` requires a complete profile (the check of
  `[tasks.build-sbkeys]`, ported): a missing or incomplete one is an error that lists the missing
  files and points to `sbkeys/generate-local-sbkeys`. pint does not generate keys itself. Other
  variants get an existing profile as it is. Fingerprints: the sha256 of each certificate and
  JSON file; a key's is its certificate's, and `config-sign.key`, a GPG key without one, is
  identified by its OpenPGP public key (the sha256 of the public part of each key packet,
  armored or binary), so regenerating it alone changes the ids.
- **EIF signing.** The `[eif]` section of the `infra-config` argument, else
  `PUBLISH_INFRA_CONFIG_PATH` (which `twoliter build --infra-toml` sets), else `<root>/Infra.toml`,
  read with `InfraConfig::from_path_or_lock` and the stale-lock guard of buildsys's
  `eif_signing_args`; relative paths resolve against the config's directory. The certificate and
  a file key are attached from their files at `/run/secrets/eif/{signing.crt,signing.key}`; a KMS
  key id and region as in-memory secrets at `/run/secrets/eif/{kms-key-id,kms-region}`. Only
  builds that make or re-sign EIFs declare them: EIF variants, and hosts with `guest-images`.
- **AWS credentials.** When signing uses KMS (an AWS-backed sbkeys profile, or a KMS EIF key for
  a build that signs EIFs), `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`, and
  `AWS_SESSION_TOKEN`, when set, become in-memory secrets at `/run/secrets/aws/<name>.env` with a
  constant fingerprint, so rotating credentials does not change ids. KMS signing also moves the
  image build into `//sdk-open` ([08](08-transforms.md#environments)).
- **Workspace links.** The scripts read `$HOME/sbkeys`, `$HOME/.aws`, `/root/eif`, and
  `$HOME/.config/aws-kms-pkcs11/config.json`, which are in the workspace, where edo refuses
  mounts. The transforms stage symlinks there instead: `sbkeys/<file>`, `eif/<file>`,
  `.aws/<file>`, and `.config/aws-kms-pkcs11/config.json -> /run/secrets/sbkeys/kms-sign.json`.
  `sbkeys/` stays a real directory, since `imghelper` writes derived files next to the keys. The
  script contract is unchanged.
- **Unique-ids.** Each transform feeds `Secret::identity()` of what it declares into its
  unique-id; secret bytes are never hashed, logged, or printed by `Debug`.
