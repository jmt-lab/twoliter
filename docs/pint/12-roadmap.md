# Roadmap

Each phase can ship on its own and has an exit criterion. twoliter keeps working, and its build
output stays unchanged, through phases 0–4.

## Phase 0: groundwork (no user-visible change)

- [x] `tools/build-scripts` crate. `git mv twoliter/embedded/*` into it, and make
      `embedded-bundle/build.rs` read from it ([04](04-build-scripts.md)).
- [x] Extract the substantive `build.Dockerfile` `RUN` bodies into scripts (`rpmbuild-package`,
      `fetch-variant-rpms`, ...).
- [x] Add `lib.rs` + `run()` to `ukisys`, `eif-builder`, `pcrsys`, `reprosys`, `pubsys`,
      `pubsys-setup`, `advisory-checker` ([03](03-multicall-tools.md)).
- [x] Extract `twoliter/src/project/` + `schema_version.rs` into `tools/twoliter-project`, with an
      `ImageResolver` trait ([06](06-legacy-loader.md#step-0-extract-toolstwoliter-project)).
- [x] Make twoliter reject `schema-version = 3` with a "use pint" message.
- [x] Expose buildsys input-set and lookaside-URL logic as library functions.

**Exit:** twoliter integration tests pass, and twoliter output for `tests/projects/local-kit` is
byte-identical (apart from known nondeterminism) before and after.

## Phase 1: pint skeleton and the v3 path

- [x] `pint/` crate at the repo root with a pinned edo git rev, the multicall dispatcher,
      `TOOLS_FINGERPRINT`, and the static-binary preflight ([02](02-crate-layout.md),
      [03](03-multicall-tools.md)).
- [x] `ProjectModel`, validation, and lowering to edo ([05](05-project-model.md)).
- [x] v3 loader ([07](07-schema-v3.md)).
- [x] Port the PoC transforms and sources (`rpm`, `kit`, `variant-repo`, `variant-image`,
      `kit-image`, lookaside) onto the shared scripts and libraries, with no copied code
      ([08](08-transforms.md)).
- [x] `pint build`, `fetch`, `update`, `debug`.
- [x] CI no-bindeps guard ([11](11-testing.md#5-no-bindeps-guard)): `make pint-guard`.

- [x] File the three edo feature requests upstream: host mounts, secrets, and a pluggable lock
      store. The lock store blocks phase 2; host mounts and secrets block phase 3.
      - Host mounts are on awslabs/edo `main` as
        [`3a6c842`](https://github.com/awslabs/edo/commit/3a6c842944d20c71e8d507c0c7409308c19d87f7),
        which pint pins, so pint bind-mounts its binary already.
      - Secrets are on [`jmt-lab/edo` `feat/secrets`](https://github.com/jmt-lab/edo/tree/feat/secrets).
      - The lock store is on [`jmt-lab/edo` `feat/lock`](https://github.com/jmt-lab/edo/tree/feat/lock), which pint
        pins at `eb3a490` (a temporary fork pin), so the lock store is available to phase 2.
        `pint update` resolves with `LockMode::Update` instead of deleting `edo.lock.json`.

**Exit:** a v3 rendition of `bottlerocket-kernel-kit` builds packages and the kit from this repo,
with output equal to the PoC's.

## Phase 2: legacy loader

- [x] Legacy front-end: Twoliter.toml v1/v2, Twoliter.override, Twoliter.lock, Cargo metadata via
      guppy and `buildsys::manifest` ([06](06-legacy-loader.md)).
- [x] Legacy state isolation under `build/pint/`.
- [x] `--legacy-layout` and `pint export`.
- [x] Golden model tests and the round-trip harness ([11](11-testing.md)).
- [x] Differential build harness.
- [x] `bundle-modules` transform ([08](08-transforms.md#module-bundling)), pulled forward from
      phase 3 because core-kit needs it.

**Exit:** `tests/projects/{local-kit,external-kit}` and the unmodified upstream core-kit and
kernel-kit repos build with pint, pass differential tests against twoliter, and need no
`just sync`. *Status:* the harness is in place
(`cargo test -p integration-tests -- --ignored pint_diff`, `make pint-diff`); the differential
runs themselves are still to be done and are what closes this phase.

## Phase 3: full build parity

- [x] EIF variants and guest images in `variant-image` (no separate `eif` transform), and the
      `variant-kmodkit`, `variant-migrations`, and `variant-repack` transforms
      ([08](08-transforms.md)).
- [x] Variant-sensitive package instances, built with their variant's macros and bconds.
- [x] edo secret support (upstream) and pint secret resolution ([09](09-secrets.md)). edo's
      secrets shipped in the pinned rev `eb3a490`, so no edo bump was needed.
- [x] Read-only bind mount of the pint binary (upstream edo, also in the pinned rev), with the
      `PINT_TOOLS_STAGING=copy` fallback (`tools::stage`, tested by
      `mount_mode_attaches_binary_read_only`).
- [x] Kit-image parity: the Rust writer orders its layers as `rpm2kit` does. The SDK-backed
      parity run against `rpm2kit` is part of the differential runs below.
- [x] Harness: EIF, PCR, migrations, and kmod kit comparisons, `repack:` targets,
      `--sbkeys-profile`, and `make pint-diff-nightly`.

**Exit:** the nightly differential suite passes for the representative `bottlerocket` variant set
on both architectures, including signed and UKI images. *Status:* the transforms, secrets, and
harness are in place; the differential runs (`make pint-diff-nightly ARCH=x86_64` and
`ARCH=aarch64`, and `cargo test -p integration-tests -- --ignored pint_diff`) are still to be done
and are what closes this phase.

## Phase 4: host commands and migration

- [x] `pint publish {repo,ami,ssm,kit,ova,setup-tuf}` via the pubsys libraries
      ([10](10-host-commands.md)).
- [x] `pubsys-setup` ported to `tough`, which also drops twoliter's tuftool bindep.
- [x] `pint predict-pcrs`, `pint repro`, `pint check {advisories,licenses}`, `pint prune`.
- [x] `pint boot-config {create,validate}`, `pint sbkeys generate`, `pint check migrations`, and
      `pint fetch --vendored`.
- [x] `pint migrate`, with the round-trip check built in ([07](07-schema-v3.md)).

**Exit:** every `Makefile.toml` task used by the bottlerocket release process has a pint
equivalent, and a release dry run completes with pint alone. *Status:* every task has an
equivalent ([10](10-host-commands.md)). These are verified on the host:
- `pint publish repo build` gives the same `targets.json` targets and hashes as the `repo`
  task's `pubsys repo`, on the same files;
- `pint publish kit` gives the same manifests as `publish-kit`, and an index that differs only
  by crane's `artifactType` (`pint_publish_kit`);
- `pint check migrations` prints what the task prints;
- `pint publish setup-tuf` writes a root role tuftool accepts.

Still to do, all of which need docker or AWS: the release dry run (`build all`, then
`publish setup-tuf`, `repo build`, `ami build`/`validate`, `ssm build`/`validate`, and `kit` with
a scratch Infra.toml and test account), `pint check licenses`, `pint boot-config` against
`cargo make boot-config`, `pint predict-pcrs --variant` against `pcrsys disk`, and publishing
from edo storage rather than `--from-legacy-layout`. `pint check advisories` needs `rpmspec`
on the host.

## Phase 5: cutover and consolidation

- [ ] Announce twoliter's deprecation, and switch the project template and docs to pint.
- [ ] Delete `twoliter/` (archive branch), `twoliter/src/tool-crates/*`, `embedded-bundle`,
      `include-env-compressed`, `unplug`, `pipesys`, `krane`, `oci-cli-wrapper`, and
      `build-scripts/legacy/` (`build.Dockerfile*`, `Makefile.toml`).
- [ ] Remove `[unstable] bindeps` and every `artifact` key. Move the workspace to stable Rust.
- [ ] Fold libraries whose only consumer is pint into pint modules (D8):
      `pint/src/{buildsys,pubsys,pcrsys,ukisys,eif,repro,...}`. `build-scripts` and
      `twoliter-project` become `pint/scripts/` and `pint/src/load/legacy/project`.
- [ ] Unify duplicated dependency versions.

**Exit:** the workspace contains only the `pint` crate (plus test crates), and there are no
nightly features or artifact dependencies.

## Risks

| Risk | Mitigation |
|---|---|
| edo lacks secret mounts or bind mounts | Resolved: both shipped in the pinned edo rev ([09](09-secrets.md)). |
| edo API churn | Pinned rev; bumps only in dedicated PRs with the nightly differential run. |
| Script contract drift between twoliter and pint | Single scripts crate plus contract tests; contract changes touch both callers in one PR. |
| Large pint binary staged per transform | Bind mount preferred; the copy is about 100 MB per transform at worst, and edo layers dedupe it. |
| A non-static dev build staged into the container | Static-binary preflight plus the `PINT_TOOLS_BINARY` override. |
| Kit OCI writer diverges from `rpm2kit` | Parity test in phase 3; fall back to running `rpm2kit` in the container. |
| Legacy edge cases (linux-firmware sources, go submodules) that `just sync` needed hand fixes for | The legacy loader reads the real buildsys metadata, so no inference is involved. Upstream repos are in the phase 2 exit criteria. |
| Duplicate dependency versions slowing workspace builds | Accepted until phase 5 (D6). |
