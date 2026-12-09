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

`pubsys-setup` builds `tuftool root ...` command lines with a `tuftool!` macro and shells out. It
is ported to the `tough` library:

| tuftool command | tough replacement |
|---|---|
| `root init` | `tough::schema::Root` construction |
| `root expire`, `set-threshold`, `set-version` | field updates on `Root` |
| `root add-key`, `gen-rsa-key` | `tough::schema::key::Key` + `tough-kms` / `tough-ssm` key sources |
| `root sign` | `tough::sign::Sign` over the canonical JSON (`olpc-cjson`) |

- The port happens inside `tools/pubsys-setup`. twoliter benefits too, and its
  `twoliter-tool-tuftool` bindep is dropped as soon as the port lands.
- Acceptance: on the same inputs and keys, the root.json produced through tough is
  byte-identical to the one produced through tuftool. A test pins this with a fixture key.

## Infra.toml

`pubsys-config` is reused as-is. pint looks for `Infra.toml` in the same places that
`Makefile.toml` does today, and `--infra-config` overrides that.
