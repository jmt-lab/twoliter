# pint: overview

`pint` is the next-generation Bottlerocket build tool. It lives at the repository root in
`pint/`, next to the existing `twoliter/` crate, and uses the
[edo](https://github.com/awslabs/edo) build engine for graph construction, content-addressed
caching, scheduling, and container environments.

The proof of concept in `bottlerocket-edo/twoliter` (referred to as "the PoC" throughout these
documents) showed that edo can drive Bottlerocket package, kit, and variant builds. pint is how
that work becomes production code without a big-bang rewrite.

## Goals

1. **One copy of the build logic.** pint reuses the existing bash build scripts, `buildsys`
   manifest parsing, `ukisys`, `pcrsys`, `eif-builder`, `pubsys`, and the rest, as shared code.
   It does not fork them. A fix lands once and both tools get it for as long as they coexist.
2. **No bindeps.** pint must not depend on cargo artifact dependencies, the
   `twoliter/src/tool-crates/*` wrappers, or the runtime tool tarball.
3. **Build legacy projects unmodified.** A project with a `Twoliter.toml` at schema-version 1 or
   2, `Cargo.toml` build metadata, and a `Twoliter.lock` builds with pint without a conversion
   step. (The PoC needed `just sync` for this.)
4. **New schema-version 3.** A `Twoliter.toml` v3 with native `package.toml` / `kit.toml` /
   `variant.toml` files. It can express everything a legacy project can, and `pint migrate`
   converts legacy projects to it.
5. **Incremental delivery.** Every phase ships on its own and is checked against twoliter by
   differential tests.
6. **Single crate at the end.** Once twoliter is retired, `pint` is the only crate left. Library
   crates with no other consumer are folded into pint modules.

## Non-goals

- Bit-for-bit reproducing twoliter's `build/` directory as pint's *native* layout. The legacy
  layout is offered as an export ([06](06-legacy-loader.md#legacy-output-layout)).
- `cargo make` compatibility.
- A mandatory Rust port of the shell scripts ([04](04-build-scripts.md)).
- testsys.

## Document index

| Doc | Topic |
|---|---|
| [01-decisions](01-decisions.md) | Decision record: resolved design questions |
| [02-crate-layout](02-crate-layout.md) | `pint/` crate, dependencies, workspace rules, CI guards |
| [03-multicall-tools](03-multicall-tools.md) | Replacing bindeps with a multicall binary |
| [04-build-scripts](04-build-scripts.md) | Shared build-scripts crate and the script contract |
| [05-project-model](05-project-model.md) | `ProjectModel` intermediate representation |
| [06-legacy-loader](06-legacy-loader.md) | Loading schema-version 1/2 projects |
| [07-schema-v3](07-schema-v3.md) | `Twoliter.toml` schema-version 3 |
| [08-transforms](08-transforms.md) | edo transforms, sources, environments |
| [09-secrets](09-secrets.md) | Signing keys and other secrets in build containers |
| [10-host-commands](10-host-commands.md) | Publish, PCR prediction, repro, advisories, TUF |
| [11-testing](11-testing.md) | Differential and round-trip testing |
| [12-roadmap](12-roadmap.md) | Phased plan, exit criteria, risks |
| [13-edo-host-mounts](13-edo-host-mounts.md) | edo feature spec: read-only host mounts for transforms |
| [14-edo-secrets](14-edo-secrets.md) | edo feature spec: secrets for transforms |
| [15-edo-lock-store](15-edo-lock-store.md) | edo feature spec: pluggable lock store and lock modes |
| [16-rebasing](16-rebasing.md) | Rebasing the pint branch onto upstream `develop` and resolving conflicts |

## Architecture at a glance

```
 Twoliter.toml v1/v2 ─┐                         ┌─ rpm / kit / variant-* / eif / ... transforms
 Cargo.toml metadata  ├─► legacy loader ─┐      │     (run shared bash scripts in SDK containers,
 Twoliter.lock        ┘                  │      │      with pint staged as ukisys, eif-builder, ...)
                                         ├─► ProjectModel ─► edo Schema ─► edo Scheduler
 Twoliter.toml v3     ┐                  │      │
 package/kit/variant  ├─► v3 loader ─────┘      └─ host commands: publish, predict-pcrs, repro, ...
 edo.lock.json        ┘                               (library calls into pubsys, pcrsys, ...)
```
