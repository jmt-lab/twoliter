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
- [ ] Expose buildsys input-set and lookaside-URL logic as library functions.

**Exit:** twoliter integration tests pass, and twoliter output for `tests/projects/local-kit` is
byte-identical (apart from known nondeterminism) before and after.

## Phase 1: pint skeleton and the v3 path

- [ ] `pint/` crate at the repo root with a pinned edo git rev, the multicall dispatcher,
      `TOOLS_FINGERPRINT`, and the static-binary preflight ([02](02-crate-layout.md),
      [03](03-multicall-tools.md)).
- [ ] `ProjectModel`, validation, and lowering to edo ([05](05-project-model.md)).
- [ ] v3 loader ([07](07-schema-v3.md)).
- [ ] Port the PoC transforms and sources (`rpm`, `kit`, `variant-repo`, `variant-image`,
      `kit-image`, lookaside) onto the shared scripts and libraries, with no copied code
      ([08](08-transforms.md)).
- [ ] `pint build`, `fetch`, `update`, `debug`.
- [ ] CI no-bindeps guard ([11](11-testing.md#5-no-bindeps-guard)).

- [ ] File the three edo feature requests upstream: [13](13-edo-host-mounts.md),
      [14](14-edo-secrets.md), [15](15-edo-lock-store.md). Feature 15 blocks phase 2; 13 and 14
      block phase 3.

**Exit:** a v3 rendition of `bottlerocket-kernel-kit` builds packages and the kit from this repo,
with output equal to the PoC's.

## Phase 2: legacy loader

- [ ] Legacy front-end: Twoliter.toml v1/v2, Twoliter.override, Twoliter.lock, Cargo metadata via
      guppy and `buildsys::manifest` ([06](06-legacy-loader.md)).
- [ ] Legacy state isolation under `build/pint/`.
- [ ] `--legacy-layout` and `pint export`.
- [ ] Golden model tests and the round-trip harness ([11](11-testing.md)).
- [ ] Differential build harness.

**Exit:** `tests/projects/{local-kit,external-kit}` and the unmodified upstream core-kit and
kernel-kit repos build with pint, pass differential tests against twoliter, and need no
`just sync`.

## Phase 3: full build parity

- [ ] `eif`, `kmodkit`, `migrations`, `repack`, and `bundle-modules` transforms
      ([08](08-transforms.md)).
- [ ] Variant-sensitive package instances.
- [ ] edo secret support (upstream) and pint secret resolution ([09](09-secrets.md)).
- [ ] Read-only bind mount of the pint binary (upstream edo); the copy fallback until then.
- [ ] Kit-image parity: the Rust writer against `rpm2kit`.

**Exit:** the nightly differential suite passes for the representative `bottlerocket` variant set
on both architectures, including signed and UKI images.

## Phase 4: host commands and migration

- [ ] `pint publish {repo,ami,ssm,kit,ova,setup-tuf}` via the pubsys libraries
      ([10](10-host-commands.md)).
- [ ] `pubsys-setup` ported to `tough`, which also drops twoliter's tuftool bindep.
- [ ] `pint predict-pcrs`, `pint repro`, `pint check {advisories,licenses}`, `pint prune`.
- [ ] `pint migrate`, with the round-trip check built in.

**Exit:** every `Makefile.toml` task used by the bottlerocket release process has a pint
equivalent, and a release dry run completes with pint alone.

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
| edo lacks secret mounts or bind mounts | Phase 3 depends on upstream work; file the requests in phase 1. The copy fallback covers bind mounts. Signing is blocked without secrets ([09](09-secrets.md#interim)). |
| edo API churn | Pinned rev; bumps only in dedicated PRs with the nightly differential run. |
| Script contract drift between twoliter and pint | Single scripts crate plus contract tests; contract changes touch both callers in one PR. |
| Large pint binary staged per transform | Bind mount preferred; the copy is about 100 MB per transform at worst, and edo layers dedupe it. |
| A non-static dev build staged into the container | Static-binary preflight plus the `PINT_TOOLS_BINARY` override. |
| Kit OCI writer diverges from `rpm2kit` | Parity test in phase 3; fall back to running `rpm2kit` in the container. |
| Legacy edge cases (linux-firmware sources, go submodules) that `just sync` needed hand fixes for | The legacy loader reads the real buildsys metadata, so no inference is involved. Upstream repos are in the phase 2 exit criteria. |
| Duplicate dependency versions slowing workspace builds | Accepted until phase 5 (D6). |
