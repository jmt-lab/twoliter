# Host-side commands

Commands that don't build anything run on the host as library calls. They never use a subprocess
or a container.

## Mapping from twoliter / cargo-make

| twoliter / `cargo make` | pint | Library |
|---|---|---|
| `twoliter update` | `pint update` | `twoliter-project` (legacy) / edo lock refresh (v3) |
| `twoliter fetch`, `fetch-sdk`, `fetch-sources` | `pint fetch` | edo source fetch |
| `build-package`, `build-kit`, `build-variant`, `repack-variant`, `build-all` | `pint build {package,kit,variant,repack,all} <name> [--arch]` | edo scheduler |
| `twoliter debug` | `pint debug {model,schema,graph}` | pint |
| `predict-pcrs` (`twoliter/src/cmd/predict_pcrs.rs`) | `pint predict-pcrs` | `pcrsys` |
| `reprosys` | `pint repro ...` | `reprosys` |
| `check-licenses` | `pint check licenses` | existing logic, moved to a lib |
| advisory checks | `pint check advisories` | `advisory-checker` |
| `publish-setup`, `publish-setup-without-key` | `pint publish setup-tuf` | `pubsys-setup` (ported to `tough`; see below) |
| `repo`, `validate-repo`, `refresh-repo`, `check-repo-expirations`, `fetch-variant` | `pint publish repo ...` | `pubsys` |
| `ami`, `ami-public`, `ami-private`, `grant-ami`, `revoke-ami`, `validate-ami` | `pint publish ami ...` | `pubsys` |
| `ssm`, `promote-ssm`, `validate-ssm` | `pint publish ssm ...` | `pubsys` |
| `publish-kit` | `pint publish kit` | `pubsys` / PoC kit publisher (`ocilot`) |
| `upload-ova`, `vmware-template` | `pint publish ova ...` | `pubsys` |
| `clean*`, `purge-*` | `pint prune` | edo storage |

The clap argument structs are taken from each tool's existing `args` module and wrapped as pint
subcommands, so the flags stay identical. Each tool's `run()` ([03](03-multicall-tools.md)) and
the typed entry points it is built on (for example `pubsys::repo::run(&RepoArgs)`) are both
public. pint calls the typed ones.

## Artifact locations

Host commands find build outputs in one of two ways:
- **from edo storage** by addr, which is the default for pint-built artifacts;
- **from the legacy `build/` layout** with `--from-legacy-layout`, so pint can publish artifacts
  that twoliter built, and the reverse.

`pubsys` currently takes filesystem paths. pint materializes the artifact into a temporary
directory (or reuses `--legacy-layout` output) and passes paths, so pubsys needs no changes.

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

`pubsys-config` is reused as-is. pint looks for `Infra.toml` in the same places that
`Makefile.toml` does today, and `--infra-config` overrides that.
