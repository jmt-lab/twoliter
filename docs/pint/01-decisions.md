# Decision record

Design questions resolved while writing the proposal. Each entry gives the decision, why it was
chosen, and the documents it affects.

| # | Question | Decision | Affects |
|---|---|---|---|
| D1 | Where does pint live? | Repository root, `pint/`, next to `twoliter/`; not under `tools/`. | [02](02-crate-layout.md) |
| D2 | How does pint depend on edo? | Git dependency on `awslabs/edo` pinned to a `rev`, bumped deliberately in its own PR. Until the lock store merges upstream, the pin is the `jmt-lab/edo` `feat/lock` fork at `eb3a490`. | [02](02-crate-layout.md) |
| D3 | How do in-container tools (`ukisys`, `eif-builder`, ...) reach the build container without bindeps? | pint is a multicall binary. It is bind-mounted read-only into the container when edo supports that, and copied into the staged `bin/` otherwise. | [03](03-multicall-tools.md), [13](13-edo-host-mounts.md) |
| D4 | How are secrets (module-signing key, sbkeys) passed to containers? | Add secret-mount support to edo's container environment. pint consumes it. | [09](09-secrets.md), [14](14-edo-secrets.md) |
| D5 | What replaces `pubsys-setup`'s calls to the `tuftool` CLI? | Port those calls to the `tough` library. No external `tuftool` binary. | [10](10-host-commands.md) |
| D6 | Dependency version skew between the PoC and the workspace (snafu 0.9, jiff 1, tabled 0.21, edition 2024) | pint declares its own versions where they differ. Duplicate versions in `Cargo.lock` are accepted until twoliter is removed. | [02](02-crate-layout.md) |
| D7 | Should pint emit the legacy `build/` layout? | Yes, via `--legacy-layout` / `pint export`, so twoliter can publish pint-built artifacts during the transition. | [06](06-legacy-loader.md) |
| D8 | What happens to library crates at the end? | Libraries whose only consumer is pint are folded into pint modules. pint becomes the only crate. | [12](12-roadmap.md) |
| D9 | Long-term stance on the bash scripts | They stay as build primitives. Ports to Rust happen opportunistically, one script at a time, each gated by differential tests. | [04](04-build-scripts.md) |
| D10 | Type and file name for schema-version 3 | Integer `schema-version = 3` in `Twoliter.toml`, consistent with v1/v2. (The PoC used the string `"3"` in lowercase `twoliter.toml`.) | [07](07-schema-v3.md) |
| D11 | How do legacy and v3 projects share build code? | Both lower into a typed `ProjectModel`. Transforms only ever see the model. | [05](05-project-model.md) |
| D12 | Can legacy twoliter and pint operate on the same checkout? | Yes. pint keeps its state under `build/pint/` and never writes `edo.lock.json` into a legacy project. | [06](06-legacy-loader.md), [15](15-edo-lock-store.md) |
| D13 | How does pint read and write `Twoliter.lock` through edo? | Through a pluggable edo `LockStore` with explicit lock modes. pint implements a `TwoliterLockStore`. | [15](15-edo-lock-store.md) |
