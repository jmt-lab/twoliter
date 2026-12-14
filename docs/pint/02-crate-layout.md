# Crate layout and dependency rules

## Location

```
twoliter/            # existing tool, unchanged in purpose until cutover
pint/                # new tool (this spec)
  Cargo.toml
  build.rs           # computes TOOLS_FINGERPRINT (see 03)
  src/
    main.rs          # multicall dispatch + clap CLI
    lib.rs
    cli/             # subcommands: build, fetch, update, migrate, export, publish, ...
    model/           # ProjectModel (05)
    load/
      legacy/        # schema-version 1/2 front-end (06)
      v3/            # schema-version 3 front-end (07)
    lower/           # ProjectModel -> edo Schema
    transform/       # edo transforms (08)
    source/          # kit-image source/vendor, lookaside
    tools/           # multicall tool table (03)
tools/
  build-scripts/     # NEW: shared script data crate (04)
  twoliter-project/  # NEW: extracted Twoliter.toml/lock/override library (06)
  buildsys/ pcrsys/ ukisys/ eif-builder/ pubsys/ ...   # gain lib.rs + run() (03)
```

`pint` is a member of the root workspace, so it can use path dependencies on `tools/*`.

## Dependencies

- **edo:** a pinned git revision (D2):
  ```toml
  edo      = { git = "https://github.com/awslabs/edo.git", rev = "<sha>" }
  edo-core = { git = "https://github.com/awslabs/edo.git", rev = "<sha>" }
  ```
  Edo bumps go in dedicated PRs that run the full differential suite ([11](11-testing.md)).

  **Temporary fork pin:** pint currently pins
  [`jmt-lab/edo` `feat/lock`](https://github.com/jmt-lab/edo/tree/feat/lock) at `eb3a490`, which
  is awslabs `main` (`83cb285`, host mounts and secrets) plus the pluggable `LockStore`,
  `LockMode`, and `Project::build_with` that the legacy loader needs (D13). It goes back to an
  awslabs rev once `feat/lock` merges upstream.
- **Shared libraries:** normal (non-artifact) path dependencies on `buildsys`, `pcrsys`,
  `ukisys`, `eif-builder`, `pubsys`, `pubsys-config`, `pubsys-setup`, `reprosys`,
  `advisory-checker`, `amispec`, `update-metadata`, `bottlerocket-variant`, `parse-datetime`,
  `build-scripts`, and `twoliter-project`.
- **Version skew (D6):** where the PoC needs newer majors than `[workspace.dependencies]`
  (snafu 0.9, jiff 1, tabled 0.21, sha2 0.11, ...), pint declares the version directly in
  `pint/Cargo.toml` instead of using `workspace = true`. The edition is 2024.

## Rules (enforced in CI)

1. **No artifact deps.** `cargo tree -p pint -e normal,build` must not contain any
   `twoliter-tool-*`, `include-env-compressed`, `krane-bundle`, `unplug`, `pipesys`, or
   `oci-cli-wrapper` crate. A CI step greps the tree output and fails on a match.
2. **No `artifact =` keys.** No dependency in `pint/Cargo.toml` uses `artifact = ...`. Because
   `[workspace.dependencies]` entries carry `artifact` keys, pint declares its `tools/*`
   dependencies as explicit `{ path = "../tools/<x>" }` instead of `workspace = true`.
3. **No forked code.** pint must not contain copies of code that lives in `tools/*` or
   `twoliter/embedded/`. Reviewers reject copy-paste. Shared logic is extracted into a library
   first.
4. **Single top-level error.** `pint::error::Error`, with snafu-forwarded per-module errors (the
   same pattern as the PoC and edo core).

## Toolchain

While twoliter and its bindeps remain in the workspace, the workspace stays on the pinned
nightly in `rust-toolchain.toml`. pint itself must not use nightly features. That keeps the
switch to stable at cutover ([12](12-roadmap.md) phase 5) down to deleting configuration.

## Release artifacts

pint ships as static `x86_64-unknown-linux-musl` and `aarch64-unknown-linux-musl` binaries.
Static linking is required because the binary also runs inside SDK containers
([03](03-multicall-tools.md)).
