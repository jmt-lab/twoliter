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
   when the project opts in (`[storage] cache-signed-artifacts = true`).

## pint side

- `pint::secrets` resolves secrets from the project and environment, reusing
  `buildsys::signing_key` for the AWS-backed key sources:
  - module-signing key: from the path or AWS source that twoliter uses today;
  - sbkeys: from the `sbkeys/` directory, or from the `signing-key` configuration (`Infra.toml` /
    AWS).
- The `rpm` transform declares `module-signing-key.pem` when `Package::module_signing` is set. The
  `variant-image`, `eif`, and `repack` transforms declare the sbkeys set when the variant enables
  secure boot or UKI signing.
- Scripts keep reading the same paths (`/run/secrets/...`), so the script contract is unchanged.

## Interim

Until edo support lands, signing-dependent builds in pint fail with a clear error ("signing
requires edo secret support"). Unsigned builds proceed. Signing parity is a phase 3 exit
criterion ([12](12-roadmap.md)).
