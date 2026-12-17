# Multicall tools: replacing bindeps

## Problem

twoliter embeds Rust tool binaries through cargo artifact dependencies (`-Z bindeps`). The
`twoliter/src/tool-crates/*` wrappers compress each binary into the twoliter executable, and
`twoliter/src/tools.rs` unpacks them into `build/tools/` at runtime. Most of these tools could
be plain library calls. A few, though, are invoked **by the build scripts inside the build
container**, so they must exist there as executables:

| Tool | Invoked from (inside container) |
|---|---|
| `ukisys` | `rpm2img` (`"${0%/*}/ukisys" merge-bootconfig` / `cmdline`), `img2img` |
| `eif-builder` | `rpm2eif`, `eif2eif`, `img2img` (`eif-builder resign`) |
| `pipesys`, `unplug` | `build.Dockerfile` stages; replaced by edo, not carried forward |

## Design

### 1. Library entry points

Every tool crate exposes the same entry point:

```rust
// tools/<tool>/src/lib.rs
pub fn run<I, T>(args: I) -> std::process::ExitCode
where
    I: IntoIterator<Item = T>,
    T: Into<std::ffi::OsString> + Clone;
```

`main.rs` becomes `fn main() -> ExitCode { <tool>::run(std::env::args_os()) }`. `run` returns an
`ExitCode` rather than a `Result` so that each tool keeps its own error format and exit codes:

- Arguments are parsed with `try_parse_from`, and a clap error calls `err.exit()`, so `--help`
  and usage errors behave as before.
- Tools that used `#[snafu::report]` print `Error: <snafu::Report>` and return 1.
  `pubsys-setup` prints the error's `Display` and returns 1. `reprosys` keeps exit code 2 for a
  comparison that did not verify, and `eif-builder` keeps exit code 2 for a missing implicit
  `build` flag.
- Async tools (`eif-builder`, `pcrsys`, `reprosys`, `pubsys`) build a multi-threaded tokio
  runtime inside `run`, so `run` must not be called from within a runtime.

Beyond `run`, pubsys, pubsys-setup, reprosys, advisory-checker, and pcrsys expose the typed
entry points the host commands call ([10](10-host-commands.md), "The library surfaces").
twoliter's behavior does not change; it still builds the binaries through bindeps until
cutover.

| Crate | Current state | Work |
|---|---|---|
| `ukisys` | `main.rs` only | Add `lib.rs`, move `pe.rs`/`error.rs` under it |
| `eif-builder` | lib + main | Add `run()` |
| `pcrsys` | lib + main | Add `run()` |
| `reprosys` | main only | Add `lib.rs` + `run()` |
| `pubsys`, `pubsys-setup`, `advisory-checker` | main only | Add `lib.rs` + `run()` |
| `buildsys` | lib (manifest only) + main | Expose more modules; see [06](06-legacy-loader.md) |

### 2. Dispatch

`pint/src/main.rs`:

```rust
fn main() {
    let argv0 = std::env::args_os().next();
    let name = argv0.as_deref().map(Path::new).and_then(Path::file_name);
    match name.and_then(|n| pint::tools::lookup(n)) {
        Some(tool) => tool.run(std::env::args_os()),   // invoked as `ukisys ...`
        None => pint::cli::run(),                      // invoked as `pint ...`
    }
}
```

- `pint::tools` is a static table: `name -> fn run`. Only tools that are needed inside the
  container or useful standalone are registered: `ukisys`, `eif-builder`, `pcrsys`,
  `bootconfig` (if needed).
- A hidden subcommand, `pint tool <name> [args...]`, gives the same dispatch without a symlink,
  for debugging.

### 3. Staging into the container (D3)

Transforms that run scripts needing tools declare `needs_tools = true`. During `stage()`:

1. Resolve `std::env::current_exe()`, or `$PINT_TOOLS_BINARY` if set.
2. **Preferred:** read-only bind-mount the binary at `/opt/pint/bin/pint` through edo's container
   environment. This needs edo support for host bind mounts, specified in
   [13-edo-host-mounts](13-edo-host-mounts.md).
3. **Fallback:** copy the binary into the staged `bin/` directory.
4. Create symlinks next to the staged scripts: `bin/ukisys -> pint`, `bin/eif-builder -> pint`.
   The scripts resolve tools with `${0%/*}/<tool>` or `PATH`, so they need no edits.

### 4. Portability preflight

The staged binary runs against the SDK container's userspace. Before staging, pint checks that
its own executable is statically linked: no `PT_INTERP` program header (parsed with the
`object` crate). If it isn't, pint fails with an actionable error: build with `--target
<arch>-unknown-linux-musl`, or set `PINT_TOOLS_BINARY` to a static build.

### 5. Cache correctness: `TOOLS_FINGERPRINT`

The transform unique-id must change when the in-container tools change, and only then. Hashing
the whole pint binary would invalidate every image whenever publish code changes. Instead:

- `pint/build.rs` computes a SHA-256 over:
  - every file exposed by the `build-scripts` crate ([04](04-build-scripts.md));
  - the source trees of the crates registered in `pint::tools` (walked from their
    `CARGO_MANIFEST_DIR`, `src/**` plus `Cargo.toml`);
  - `Cargo.lock` entries for those crates' transitive dependencies;
  - the sections of the workspace `Cargo.toml` they inherit or build with
    (`[workspace.package]`, `[workspace.dependencies]`, `[workspace.lints]`, `[profile]`,
    `[patch]`).
- It is exported as `pint::TOOLS_FINGERPRINT: &str`.
- Every transform with `needs_tools = true` includes it in `get_unique_id`.

## Retired by this design

At cutover these are deleted: `twoliter/src/tool-crates/*`, `twoliter/src/tools.rs`,
`tools/include-env-compressed`, the `[unstable] bindeps` entry in `.cargo/config.toml`, and every
`artifact = [...]` key in `[workspace.dependencies]`.
