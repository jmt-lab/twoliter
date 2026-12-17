# Host-side commands

Commands that don't build anything run on the host as library calls. They don't use a container,
and only one uses a subprocess: `pint sbkeys generate` (see the exceptions below). Tasks that need
the SDK's tools run as edo transforms in the SDK instead.

## Mapping from twoliter / cargo-make

| twoliter / `cargo make` | pint | Library |
|---|---|---|
| `twoliter update` | `pint update` | `twoliter-project` (legacy) / edo lock refresh (v3) |
| `twoliter fetch`, `fetch-sdk`, `fetch-sources` | `pint fetch` | edo source fetch |
| `fetch-vendored` | `pint fetch --vendored` | edo `cargo-vendor` transform, and an `sdk-task` transform running `build-scripts/vendor-go-sources` |
| `build-package`, `build-kit`, `build-variant`, `repack-variant`, `build-all` | `pint build {package,kit,variant,repack,all} <name> [--arch]` | edo scheduler |
| `twoliter debug` | `pint debug {model,schema,graph}` | pint |
| `predict-pcrs` (`twoliter/src/cmd/predict_pcrs.rs`) | `pint predict-pcrs {--ami-id,--variant}` | `pcrsys::{predict_ami,predict_disk}` |
| `reprosys` | `pint repro {resolve,download,compare}` | `reprosys::{resolve,download,compare}` |
| `check-licenses` | `pint check licenses [--allow-failure]` | `sdk-task` transform running `build-scripts/check-licenses` |
| `check-migrations` | `pint check migrations` | `pint::check::migrations` (a port of the task) |
| advisory checks | `pint check advisories` | `advisory_checker::validate_advisories` |
| `boot-config`, `validate-boot-config` | `pint boot-config {create,validate}` | `sdk-task` transforms running `build-scripts/boot-config` |
| `build-sbkeys` | `pint sbkeys generate [--profile] [--variant]` | the profile check, then `sbkeys/generate-local-sbkeys` |
| `publish-setup`, `publish-setup-without-key` | `pint publish setup-tuf [--without-key]` | `pubsys_setup::setup` (ported to `tough`; see below) |
| `repo`, `validate-repo`, `refresh-repo`, `check-repo-expirations`, `fetch-variant`, `fetch-friendly-variant`, `fetch-ova` | `pint publish repo {build,validate,refresh,check-expirations,fetch-variant [--friendly]}` | `pubsys::{build_repo,validate_repo,refresh_repo,check_repo_expirations,fetch_variant}` |
| `ami`, `ami-public`, `ami-private`, `grant-ami`, `revoke-ami`, `validate-ami` | `pint publish ami {build,public,private,grant,revoke,validate}` | `pubsys::{build_ami,publish_ami,validate_ami}` |
| `ssm`, `promote-ssm`, `validate-ssm` | `pint publish ssm {build,promote,validate}` | `pubsys::{build_ssm,promote_ssm,validate_ssm}` |
| `publish-kit` | `pint publish kit <kit> --publish-vendor <v>` | `pint::publish::kit` (`ocilot`) |
| `upload-ova`, `vmware-template` | `pint publish ova {upload,template}` | `pubsys::upload_ova` |
| `clean*`, `purge-go-vendor`, `purge-cargo` | `pint prune [--all] [--legacy] [--go-vendor] [--cargo]` | edo storage (`prune_local`, `prune_local_all`) |

The dev-loop tasks with no release role (`check-fmt`, `check-lints`, `check-clippy`,
`check-shell`, `check-golangci-lint`, `unit-tests`) have no pint equivalent, and `setup`,
`setup-build`, and `cargo-metadata` are what the edo scheduler does.

## The library surfaces

Each tool kept its `run()` ([03](03-multicall-tools.md)) and gained typed entry points that set
up no logger and build no runtime, so pint calls them from inside its own runtime:

- **pubsys:** the `aws`, `repo`, `kit`, and `vmware` modules are public, as are each
  subcommand's `XArgs` struct and fields. The typed entry points are
  `pubsys::{build_repo, ..., publish_kit}(infra_config_path, &XArgs)` in `lib.rs`, which
  return one opaque `pubsys::Error` that wraps the error chain. The module `run` functions
  take the Infra.toml path instead of the whole `&Args`. They stay crate-private, so their
  nested error enums don't become public API.
- **pubsys-setup:** `pubsys_setup::setup(infra, &SetupArgs)`, which is async.
- **reprosys:** `resolve(&AwsArgs)`, `download(&AwsArgs, out_dir)`, and
  `compare(CompareArgs) -> Verdict`. `pint repro compare` exits with `EXIT_NOT_VERIFIED`
  (2) on `Verdict::Failed`, as `reprosys compare` does.
- **advisory-checker:** `validate_advisories(advisories, packages, os_prefix)` and
  `cross_os()`. As `run()` does, pint strips `rpm --eval %{_cross_os}` from the package names
  unless `--os-prefix` overrides it: on a host without the SDK's macros that is the macro's
  literal text, which is also how `rpmspec` prints the names. The check still runs
  `rpmspec -q` for each spec, so `rpmspec` must be on the host's PATH, as it is for
  twoliter's CI.
- **pcrsys:** `predict_ami(ami_id, region, profile)` and `predict_disk(image, efi_vars,
  platform)` return the `PcrPredictions` that `pcrsys` prints.

Every `--help` of the four tools is unchanged.

pint builds pubsys's argument structs with pubsys's own clap definitions, from the strings the
`Makefile.toml` task would pass (`Argv` in `pint/src/cli/publish.rs`). pubsys's parsers (dates,
files read at parse time, AWS arch names) therefore apply unchanged, and each `pint publish`
option is named after the pubsys option it feeds (a test checks this). There are two
exceptions. pubsys's `--build` (in `fetch-variant`) is `--build-id`, as in every other command.
pubsys's `--vendor` (in `publish-kit`) is `--publish-vendor`, because `--vendor` is pint's
global registry override. Defaults come from the task's `PUBLISH_*`/`BUILDSYS_*` variables:
`--repo default`, `<project>/roles/<repo>.root.json`, `<project>/keys/<repo>.pem`, the
`tools/pubsys/policies` files, the embedded default waves, and the `Makefile.toml` file names
(`pint/src/cli/artifacts.rs`).

pubsys and pubsys-setup log with `log`. edo's tracing subscriber is installed with
`tracing-log`, so their records reach pint's log (and the event log) unchanged. Commands that
create no edo context install the same subscriber (`init_logging`).

## Artifact locations

Host commands find build outputs in one of two ways:
- **from edo storage**, the default for pint-built artifacts. The variant's images (or a kit's
  archives, one build per arch) are copied with `pint export`'s per-artifact logic into a
  `.pint-publish-*` staging directory in the project, which is removed afterwards. It sits in
  the project because images can be gigabytes, too big for a tmpfs `/tmp`. `publish repo build`
  is the exception: pubsys links the images and other targets into the repo rather than copying
  them, so it copies them into the `build/` layout, which outlives the command.
- **from the legacy `build/` layout** with `--from-legacy-layout`, so pint can publish artifacts
  that twoliter built, and the reverse.

What the commands write (AMI IDs, SSM parameters, repos and their `latest` link) goes into the
`build/` layout in both cases, where the tasks write it. Later commands, from pint or twoliter,
find it there. A v3 variant has no `Cargo.toml` for pubsys's `--variant-manifest`, so pint writes
one from the model into the staging directory.

## Kits: `ocilot` instead of krane

`pint publish kit` pushes each arch's archive the way `crane push` pushes an unpacked layout:
blobs first, then the manifest with its archive bytes. So the per-arch manifests and their
digests are those of `twoliter publish kit`. The multi-platform index differs in one field:
`crane index append` (0.21.8) puts an `artifactType` (the config media type) on each descriptor,
and `ocilot` 0.4's descriptors have no such field. The index is otherwise the same: an OCI image
index of the manifests in arch order, each with its config's `platform`. The ignored
integration test `pint_publish_kit` pushes the same archives with `pubsys publish-kit` and
`pint publish kit` to `krane registry serve`. It checks that the manifests are identical, that
the indexes are equal without `artifactType`, and that krane still adds it.

## SDK tasks and the subprocess exception

`check-licenses` and `boot-config` need the SDK's `cargo deny` and `bootconfig`. Their scripts
live once, in `build-scripts/scripts/` (D-contract): twoliter's legacy `Makefile.toml` mounts
them into its `docker run`, and pint runs them through the `sdk-task` transform
(`pint/src/transform/sdk_task.rs`) in the isolated SDK, with no network:

- `//checks/licenses` stages `sources/` and the `//sources/vendor` crates
  (`CARGO_HOME=vendored/.cargo`, as the task mounts them). It exists whenever `sources/` is a
  Cargo workspace, as the task runs whether or not a package builds from it. `--allow-failure`
  (`BUILDSYS_ALLOW_FAILED_LICENSE_CHECK`) passes the context argument
  `allow-failed-license-check=true`, which adds `--allow-failure` to the script; a failure it
  lets through leaves a `license-check-failed` marker in the output, and pint warns instead of
  reporting a pass.
- `//checks/boot-config` applies `bootconfig-input` to a copy of `bootconfig.data` (or a new
  file), and pint copies the result to the project root. `//checks/boot-config-validate` lists
  `bootconfig.data`. These elements exist only when their input files do.

`pint sbkeys generate` is the one host command that runs a subprocess. It ports the task's
profile check to Rust (the same files, for UKI or non-UKI images). When there is no profile, it
runs the project's `sbkeys/generate-local-sbkeys --sdk-image <locked SDK> --output-dir
<profile>`, which drives docker itself, as twoliter's task does.

`pint fetch --vendored` builds `//sources/vendor` (cargo) and `//sources/go-vendor`. The latter
is an `sdk-task` in the network-enabled SDK running `build-scripts/vendor-go-sources` over the
Go modules found in `sources/` the way twoliter's `find_go_modules` finds them. Like the task,
it runs `go work vendor` for a module with a `go.work` and `go mod vendor` otherwise, with
`go-latest` when the SDK has it; a module with no dependencies has no `vendor/` and is skipped.
edo-core's `go-vendor` transform does neither, so pint does not use it. The `rpm` transform
overlays the `vendor/` directories on the staged `sources/`, so builds need no network for them.

## TUF without `tuftool` (D5)

`pubsys-setup` used to build `tuftool root ...` command lines with a `tuftool!` macro and shell
out. It now uses the `tough` library (`tools/pubsys-setup/src/lib.rs`):

| tuftool command | tough replacement |
|---|---|
| `root init`, `expire 'in 52 weeks'`, `set-threshold <role> 1` | one `tough::schema::Root` literal (`new_root`) |
| `root add-key` | `tough-kms` / `tough-ssm` / `LocalKeySource` key sources, mapped from Infra.toml's `signing_keys` the way tuftool parsed their URL form |
| `root gen-rsa-key` | `aws-lc-rs` RSA-2048 key, written as PKCS#8 PEM through `LocalKeySource` |
| `root sign` | `tough::editor::signed::SignedRole::new` |

- twoliter's `twoliter-tool-tuftool` bindep is gone; the twoliter tools directory no longer has
  a `tuftool` binary.
- `pubsys_setup::setup(infra, &SetupArgs)` is async, with no logger or runtime of its own, so
  pint calls it from inside its runtime; the root role download uses async `reqwest`.
- `env` signing keys are refused with an error. tuftool never accepted their URL form either.
- Acceptance: RSA-PSS signatures are randomized, so the root.json can't be byte-identical to
  tuftool's. The `matches_tuftool_fixture` test, with a fixture key and a root.json generated
  once with tuftool 0.17 (`tools/pubsys-setup/tests/fixtures`), checks three things: the
  canonical (`olpc-cjson`) `signed` section is byte-identical, the signature key IDs are equal,
  and the signature verifies with tough. tuftool `create` and `download` accept a generated root
  role.

## Infra.toml

`pubsys-config` is reused as-is. `pint publish` reads `<project>/Infra.toml`
(`PUBLISH_INFRA_CONFIG_PATH`'s default), or its `Infra.lock`, through
`InfraConfig::from_path_or_lock`; `--infra-config-path` (or `--infra-config`) overrides it.
