# Legacy project loader (schema-version 1 and 2)

## Requirement

pint must build an existing twoliter project **without modifying it and without a conversion
step**. A project is legacy when its `Twoliter.toml` has `schema-version = 1` or `2`.

## Step 0: extract `tools/twoliter-project`

Today `twoliter/src/project/` (the `Project` struct, `migrate/`, `lock/`, `vendor.rs`, overrides)
and `schema_version.rs` live inside the twoliter binary crate. Move them into a library crate,
`tools/twoliter-project`:

- twoliter depends on it, with no behavior change;
- pint depends on it, so it parses, migrates, verifies, and writes `Twoliter.lock` **exactly**
  as twoliter does;
- the `docker`/`krane` specific pieces of lock resolution sit behind a trait (`ImageResolver`).
  twoliter implements it with `krane`, pint with edo's `oci` vendor / `ocilot`.

The trait, as extracted:

```rust
#[async_trait]
pub trait ImageResolver: Debug + Send + Sync {
    async fn get_manifest(&self, uri: &str) -> Result<Vec<u8>>;          // raw JSON
    async fn get_config_labels(&self, uri: &str) -> Result<HashMap<String, String>>;
    async fn pull_oci_image(&self, path: &Path, uri: &str) -> Result<()>;
}
```

`twoliter-project` owns the JSON canonicalization (`olpc-cjson`) of manifests before it computes
lock digests, so every implementation produces the same `Twoliter.lock`. twoliter's
`KraneResolver` wraps `oci_cli_wrapper::ImageTool`, which also canonicalizes; doing it twice is
idempotent. The crate does not depend on `oci-cli-wrapper`: the lock code has its own small
`Architecture` deserializer, and kit metadata is read from the config label map.
`Project::create_lock`, `Project::load_lock`, and `Project::fetch` take `&dyn ImageResolver`.
The async `fs` wrappers moved here too, as `twoliter_project::fs`, and twoliter re-exports them
as `common::fs`.

As part of the same work, the v1/v2 schema parser recognizes `schema-version = 3` and fails with
"this project uses schema-version 3; build it with `pint`".

## Inputs and mapping

| Legacy input | Read with | `ProjectModel` field |
|---|---|---|
| `Twoliter.toml` v1/v2 (v1 is migrated in memory) | `twoliter-project` | `release_version` (free-form string), `project_vendor`, `sdk`, `vendors`, `external_kits` |
| `Twoliter.override` | `twoliter-project` | `overrides` |
| `Twoliter.lock` | `twoliter-project::lock` | `lock` (sdk and kit digests, source image URIs) |
| Cargo workspace (`packages/`, `kits/`, `variants/`) | `guppy::MetadataCommand` (already a workspace dependency) | package, kit, and variant discovery; `[build-dependencies]` become `depends` edges |
| `packages/*/Cargo.toml` `[package.metadata.build-package]` | `buildsys::manifest::BuildPackage` | `Package` fields (external-files, package-name, source-groups, variant-sensitive, package-features, module-signing, releases-url) |
| `packages/*/<rpm_name>.spec` | path convention, as in buildsys | `Package::spec` |
| `kits/*/Cargo.toml` `[package.metadata.build-kit]` | `buildsys::manifest::BuildKit` | `Kit` (vendor, kit-name); packages come from build-dependencies |
| `variants/*/Cargo.toml` `[package.metadata.build-variant]` | `buildsys::manifest::BuildVariant` | `Variant::manifest`, used verbatim |
| `sources/` workspace | path, plus `source-groups` | input sets for packages that build first-party code |

### Input sets

A package's unique-id must change exactly when buildsys's `rerun-if-changed` set would trigger a
rebuild. The legacy loader computes `Package::inputs` with buildsys's existing rules: the package
directory, every listed `source-groups` directory under `sources/`, and the external-file
digests. That rule code is extracted from `tools/buildsys/src/{builder,project,spec}.rs` into
`buildsys` library functions, so twoliter and pint share it.

### External files

Every `external-files` entry already carries a `sha512`. That maps directly to an edo lookaside
source with `ref = "sha512:<digest>"` plus the upstream URL. `force-upstream` disables the
lookaside cache for that entry. The lookaside URL scheme (`<cache>/<file>/<sha512>/<file>`) is
reused from `tools/buildsys/src/cache.rs`, not reimplemented. No `just sync` digest pass is
needed.

`bundle-modules = ["go"|"rust"]` entries produce a vendoring transform node in front of the
package ([08](08-transforms.md#module-bundling)).

### Package, kit, and variant edges

`cargo metadata` runs once (with twoliter's flags, `--offline --all-features`) on the workspace
`Cargo.toml`, or, as twoliter allows, the deprecated `variants/Cargo.toml` when there is none
(both is an error), and its output is kept at `build/pint/cargo-metadata.json`. Each `Cargo.toml` under `packages/`, `kits/`, and
`variants/` is read with `buildsys::manifest::Manifest::with_graph` over that one graph, and its
direct dependencies (`Manifest::direct_dependencies`) are classified by the dependency's build
type:

| Item | `[build-dependencies]` | `[dependencies]` |
|---|---|---|
| package | packages → `depends`, kits → `kits` | packages → `depends` (RPM `Requires`, which kits and variants that ship the package ship too) |
| kit | packages → `packages`, kits → `kits` | kits → `kits` |
| variant | packages → `local_packages`, kits → `kits` | kits → `kits` |

Packages are keyed by their buildsys name (`package-name`, else the Cargo name), kits by
`kit-name`, and variants by directory name, as buildsys names them.

### `Twoliter.lock`

`twoliter-project` reads the lock (`LockFile::read`) with twoliter's checks. The loader then
checks it offline against `Twoliter.toml`: the declared SDK must be locked at its name, vendor,
and version, and every declared kit must be locked. A mismatch fails with
"`Twoliter.lock` is out of date: ...; run `pint update`". Kits that only the lock names (the
dependencies of the declared ones) become external kits too, since twoliter fetches every
locked kit, and a project that declares no SDK (it comes from its kits) takes it from the lock.

The lock translates into the model's lock, keyed by address: the SDK as a `twoliter-image`
source and each kit as a `kit-image` source, both with `ref = "twoliter:<digest>"`. The URI is the
image's effective location (`Twoliter.override` applied), not the lock's `source`, which keeps
the original vendor's. Both sources verify the pulled manifest list with
`twoliter_project::manifest_digest`, the digest scheme twoliter locks with. edo's merkle digest
cannot be derived from it offline, so the SDK uses pint's `twoliter-image` source rather than
edo-core's `image`.

`Twoliter.override` is keyed per image (`[<vendor>.<image>] registry/name`). The model carries it
as `Overrides::image`, which v3 expresses as `[image.<vendor>.<image>]` in
`Twoliter.override.toml`. Per-image redirects win over vendor redirects. For a v3 project that
resolves through one, lowering gives the image a vendor of its own,
`//vendor/<vendor>[-sdk]/<image>`.

### Update flow

- `pint build`, `fetch`, and `debug` hand the translated lock to edo through a
  `TwoliterLockStore` in `LockMode::Frozen`, stamped with the project's requirements digest. edo
  never resolves a legacy project, and the store's `store()` is an error naming `pint update`.
- `pint update` calls `twoliter_project::Project::create_lock` with an `ocilot`-backed
  `ImageResolver` (`OcilotResolver`), so `Twoliter.lock` is written byte for byte as
  `twoliter update` writes it, then reloads the project against the new lock.

## State isolation (D12)

In legacy mode pint:
- keeps all of its state under `<root>/build/pint/` (edo storage, logs, in-memory lock
  translation);
- never writes `edo.lock.json` into the project;
- runs `cargo metadata` with `--locked` when the project has a `Cargo.lock`, and removes the one
  cargo creates when it has none, so the project's `Cargo.lock` is never written;
- reads `Twoliter.lock` and writes it only on `pint update`, through `twoliter-project`, in the
  exact twoliter format, using a `TwoliterLockStore` plugged into edo
  ([15-edo-lock-store](15-edo-lock-store.md));
- leaves `build/tools`, `build/rpms`, `build/kits`, and `build/images` alone unless
  `--legacy-layout` is given.

That allows `twoliter make build` and `pint build` to run against the same checkout, which the
differential tests depend on.

## Legacy output layout (D7)

`pint build ... --legacy-layout` (or `pint export --legacy-layout <target>` after a build)
materializes artifacts from edo storage into twoliter's layout:

```
build/rpms/<package>/*.rpm
build/kits/<kit>/<arch>/...
build/kits/<kit>/<kit>-v<version>-<build-id>-<arch>.tar
build/images/<arch>-<variant>/<version>-<build-id>/...   (plus the `latest` symlink)
build/external-kits/<vendor>/<kit>/<arch>/...
```

Exact paths are taken from twoliter's `Makefile.toml` and `buildsys` constants and asserted by a
test: the directories are `Makefile.toml`'s `BUILDSYS_{PACKAGES,KITS,IMAGES,EXTERNAL_KITS}_DIR`,
read from the embedded copy in `build-scripts`, and the paths under them come from
`buildsys::layout` and `twoliter_project::external_kit_dir`, which buildsys and twoliter use
themselves.

A target exports what twoliter's task for it leaves under `build/`: `package` exports the
package and the packages it depends on, `kit` the kit, the local kits it depends on, and their
packages, and `variant` the images, its packages, and its kits; the local kits that those
packages build against, their packages, and every external kit the build pulled (or that a
`kit-override` pins), come along. A variant's variant-sensitive packages come from the keyed
build it installs. The build id of `<version>-<build-id>` comes from the same `git describe`
that `pint build` uses. `external-kit-metadata.json`, which `twoliter fetch` writes, is not
exported.

Each kit also gets the OCI archive `rpm2kit` writes, which `twoliter publish-kit` pushes,
rebuilt from the stored kit image: the same layers, in the stored image's order (`rpm2kit`'s),
config, and metadata label. Every package, kit, and variant directory (and the kit's earlier
archives for the arch) is removed before it is written, as buildsys cleans its outputs, so
files from an earlier build do not linger. An export first resolves every artifact it copies
and finds it in storage, so one that cannot run (nothing built yet, or a missing signing
profile) fails before it removes anything. A repack, which replaces every version under
`build/images/<arch>-<variant>/`, is unpacked next to that directory and then moved into its
place. The purpose is that `twoliter publish` /
`cargo make ami` / `repo` can consume pint-built artifacts during the transition.

## Failure behavior

- An unknown `build-*` metadata key is a hard error, the same as buildsys.
- A package directory without `Cargo.toml` is ignored, the same as cargo.
- A project that mixes legacy metadata with v3 `package.toml` is only valid under schema-version
  3 ([07](07-schema-v3.md#mixed-mode)).

## Reference projects

The loader must load all of `tests/projects/{project1,local-kit,external-kit,guest-images-kit,guest-images-graph}`
and the upstream `bottlerocket-core-kit`, `bottlerocket-kernel-kit`, and `bottlerocket` repos.
Golden `ProjectModel` JSON for the test projects is checked in ([11](11-testing.md)).
