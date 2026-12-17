# `Twoliter.toml` schema-version 3

## Principles

1. **Integer discriminant, same file name (D10).** `schema-version = 3` in `Twoliter.toml`. The
   PoC's string `"3"` and lowercase `twoliter.toml` are not accepted.
2. **Lossless relative to legacy.** Every `ProjectModel` produced by the legacy loader can be
   written as v3 and read back to an equal model ([11](11-testing.md#round-trip)).
3. **Incremental migration.** A v3 project may still describe individual packages, kits, or
   variants with legacy `Cargo.toml` metadata ([mixed mode](#mixed-mode)).
4. **edo escape hatch.** An `edo.toml` next to any pint file is merged on top of the generated
   schema, as in the PoC (see its `doc/config/edo-toml-merge.md`).

## `Twoliter.toml`

```toml
schema-version = 3
release-version = "1.42.0"        # strict semver in v3
project-vendor = "bottlerocket"

[sdk]
name = "bottlerocket-sdk"
vendor = "bottlerocket"
version = "=0.83.0"

[vendor.bottlerocket]
registry = "public.ecr.aws/bottlerocket"

[[kit]]                            # external kit dependencies
name = "bottlerocket-core-kit"
vendor = "bottlerocket"
version = "=10.0.0"

[lookaside]                        # optional
url = "https://cache.bottlerocket.aws"   # HTTP lookaside (legacy behavior)
# or: bucket = "..." prefix = "..."      # S3 (PoC behavior)

[storage]                          # optional, maps to edo caches
build-cache = { ... }
output-cache = { ... }

[layout]                           # optional, defaults shown
packages = "packages"
kits = "kits"
variants = "variants"
sources = "sources"
```

This is the PoC shape with these changes:
- the top-level fields are not nested under `[project]`;
- `project-vendor` is added (legacy parity);
- `[lookaside]` accepts the legacy HTTP form;
- `[layout]` is added so non-standard trees don't need edo overrides.

## `packages/<name>/package.toml`

```toml
[package]
name = "kernel-6.1"
rpm-name = "kernel-6.1"            # legacy build-package.package-name
spec = "kernel-6.1.spec"           # default: <rpm-name>.spec
depends = ["microcode"]
source-groups = []
variant-sensitive = false          # bool | "platform" | "runtime" | "family" | "flavor"
package-features = []
module-signing = false
releases-url = "https://..."

[[package.external-files]]
url = "https://cdn.amazonlinux.com/.../kernel-6.1.190-...src.rpm"
sha512 = "f2356d8b..."
path = "kernel.src.rpm"            # optional output name
force-upstream = false
# bundle-modules = ["go"]  bundle-root-path = "..."  bundle-output-path = "..."
```

Field names match the legacy `build-package` keys one-to-one, so `pint migrate` is a mechanical
rewrite. This differs from the PoC's `[[package.source]] url/ref/out` form. The PoC form is
accepted as an alias: `ref = "sha512:<x>"` maps to `sha512 = "<x>"`.

## `kits/<name>/kit.toml`

```toml
[kit]
name = "bottlerocket-kernel-kit"
vendor = "bottlerocket"
packages = ["kernel-6.1", "kernel-6.12", "microcode"]
```

## `variants/<name>/variant.toml`

A direct serialization of `buildsys::manifest::BuildVariant` under `[variant]`, plus
`local-packages`, `kits`, and the attribute overrides. Keys keep their legacy kebab-case names
(`included-packages`, `image-format`, `image-layout`, `supported-arches`, `kernel-parameters`,
`image-features`, `eif-pcie-flags`, `eif-kernel-format`, `guest-images`, `platform`, `runtime`,
`family`, `version`, `flavor`).

## Lockfile

v3 projects use `edo.lock.json` at the project root. `pint update` refreshes it with edo's lock
refresh. `Twoliter.lock` is ignored, and its presence produces a warning.

## Mixed mode

In a v3 project, for each directory under `packages/`, `kits/`, and `variants/`:
1. if `package.toml` / `kit.toml` / `variant.toml` exists, it is authoritative;
2. otherwise, if a `Cargo.toml` with `[package.metadata.build-*]` exists, the legacy reader is
   used for that directory only;
3. if both exist, it is an error unless `Cargo.toml` has no `build-*` metadata. (A package that
   also contains Rust code can keep its `Cargo.toml`.)

## `pint migrate`

```
pint migrate [--dry-run] [--only packages|kits|variants|project] [--keep-cargo]
```

1. Load with the legacy loader and validate.
2. Write `Twoliter.toml` v3 and the per-directory files from the model.
3. Translate `Twoliter.lock` into `edo.lock.json`, so digests are preserved without re-resolving.
4. Unless `--keep-cargo` is given, remove the `[package.metadata.build-*]` tables, and remove the
   `Cargo.toml` / `build.rs` stubs that only existed to carry buildsys metadata.
5. Reload as v3 and assert that the models are equal. On mismatch, roll back and print the diff.

`pint::migrate::migrate` (`pint/src/migrate/inplace.rs`) plans these steps as file operations
and applies them to a staging copy of the project (without `build/`, storage, or VCS metadata).
The copy follows symlinks, so staged writes never reach a link's target, and every operation's
path is relative to the project and stays in it. The copy must reload as v3 into the same
normalized model; only then are the operations applied in place, and they are undone if the
project then does not load (an undo that fails is reported with the paths it could not
restore). `--dry-run` stops after the check and prints the plan, with a diff of each edited
file; it writes nothing, not even the legacy loader's `cargo metadata` copy under `build/pint/`.

- **Stubs:** a `Cargo.toml` is a stub when its directory builds no Rust target: no `src/`, no
  binaries, examples, tests, or benches, and any `[lib]` or build script points outside the
  directory (the shared `../packages.rs`, `../build.rs`) or only runs buildsys. With no `build`
  key, that build script is the directory's `build.rs`, if any, as Cargo runs it. A stub is removed,
  together with an in-directory buildsys `build.rs`. Any other `Cargo.toml` keeps its formatting
  and comments (`toml_edit`) and loses only its `build-*` tables and its dependencies on removed
  stubs. Workspace members that were stubs are dropped, and a `dir/*` glob that matched stubs
  becomes the directories it matches that keep a `Cargo.toml`: Cargo refuses a matched directory
  with none, which each removed stub leaves. A workspace left with no members, and
  no package of its own, is removed with its `Cargo.lock`, as are `packages.rs`, `kit.rs`,
  `variants.rs`, and the buildsys `build.rs` of each class directory once no manifest there
  uses them.
- **`Twoliter.toml`** is regenerated from the model, so its comments are lost. The legacy
  `Twoliter.override` and `Twoliter.lock` are removed: `Twoliter.override.toml` and
  `edo.lock.json` replace them. The lock is restamped with the requirements digest of the
  project as migrated.
- **`--only`** migrates one class. The rest stays legacy in mixed mode, and so does every
  migrated item that a legacy `Cargo.toml` depends on, transitively. The legacy reader names a
  dependency, such as a kit's package, through that dependency's own build metadata.
- **`--keep-cargo`** touches no `Cargo.toml`. A directory whose `Cargo.toml` has build metadata
  cannot also have its v3 file, so it stays in mixed mode.
- A project that does not validate is refused.
- **Rebuilds:** the models are equal, but each item's directory is a build input, so replacing
  its `Cargo.toml` with `package.toml` (or `kit.toml`, `variant.toml`) changes the unique ids of
  its transforms and of their dependents: the first build after a migration rebuilds them. The
  set of transforms is unchanged (`migration_keeps_transforms`).

## Version detection

```rust
#[derive(Deserialize)]
struct Probe { #[serde(rename = "schema-version")] v: toml::Value }
```

| Value | Result |
|---|---|
| `1` or `2` | legacy loader |
| `3` | v3 loader |
| string (`"3"`) | error: "schema-version must be an integer" |
| anything else | error listing the supported versions |
