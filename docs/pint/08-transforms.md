# Transforms, sources, and environments

## Environments

The SDK image is the base of two container environments:

| Addr | Network | Used by |
|---|---|---|
| `//sdk-isolated/<sdk>` | off | rpm, kit, variant-repo, variant-image, variant-migrations, variant-kmodkit |
| `//sdk-open/<sdk>` | on | module bundling (go/cargo vendoring), variant-repack, and variant-image when it signs with KMS |

Signing with AWS KMS reaches AWS: when the sbkeys profile has `kms-sign.json`, or the variant
signs EIFs (an EIF variant, or a host with `guest-images`) and the `Infra.toml` `[eif]` key is in
KMS, lowering puts `variant-image` in `//sdk-open`. `variant-repack` is always
there, as twoliter's `imgrepack` stage runs with `--network host`.

`<sdk>` is a short token of the pinned or locked SDK digest. edo names the image it loads into
the container runtime after the environment's address (`edo-sdk-isolated-<sdk>`) and reuses an
image of that name without comparing contents, so the token keeps another project's, or an
older, SDK from being reused. Until the SDK is locked the addresses have no token.

These replace `unplug` and the network setup in `build.Dockerfile`. Container settings such as
pids limit and ulimits come from `[config.container]` in an `edo.toml` overlay, as in the PoC.
pint's defaults match `build.Dockerfile`.

`pipesys` (passing file descriptors for the bypass/output sockets) is not needed: edo stages
inputs and reads outputs through the environment's `Vfs`.

## Transform table

Each transform runs the `build-scripts` ([04](04-build-scripts.md)) of the `build.Dockerfile`
stage it replaces, in the same order and as the same user, and satisfies each script's contract.

| Kind | Addr | Script | Tools ([03](03-multicall-tools.md)) | Source in PoC |
|---|---|---|---|---|
| `rpm` | `//packages/<p>` | `rpmbuild-prepare`, `builder-group-rpm`, `rpmbuild-builddep`, `rpmbuild-package`, `rpmbuild-collect` | none | `src/rpm/package.rs`, reworked to call the scripts |
| `bundle-modules` | `//packages/<p>/bundle/<file>` | `vendor-go-modules` / `vendor-cargo-modules` (the bodies `docker-go` / `docker-cargo` run for buildsys) | none | new |
| `kit` | `//kits/<v>/<k>` | `build-kit` (runs `rpm2kit`) | none | `src/kit/transform.rs`; see note |
| `variant-repo` | `//variants/<v>/repo` | `rpm-macros-and-bconds`, `build-metadata-rpm`, `fetch-variant-rpms` | none | `src/variant/repo/transform.rs` |
| `variant-image` | `//variants/<v>` | `build-variant-image` (runs `rpm2img` with `imghelper`, `partyplanner`, `guest-images-helper`, or `rpm2eif` with `eif-sign-helper` for EIF variants) | `ukisys`, `pcrsys`, `eif-builder` | `src/variant/rpm2img/mod.rs` |
| `variant-kmodkit` | `//variants/<v>/kmodkit` | `build-kmodkit` (runs `rpm2kmodkit`) | none | new |
| `variant-migrations` | `//variants/<v>/migrations` | `build-migrations` (runs `rpm2migrations`) | none | new |
| `variant-repack` | `//variants/<v>/repack` | `repack-variant-image` (runs `img2img`, or `eif2eif` for EIF variants) | `ukisys`, `pcrsys`, `eif-builder` | new |
| `advisory-check` | `//advisory-check` | none (host, `advisory-checker` lib) | none | `src/rpm/advisory` (to be replaced by the lib) |

**EIF note:** EIF variants are built by `variant-image`, not a separate transform:
`build-variant-image` already dispatches to `rpm2eif`, as it does for twoliter. A host variant's
`guest-images` add each guest's `//variants/<guest>` to its dependencies; the guest images are
staged under `guests/build/images/<arch>-<guest>/`, which `rpm2img` reads through
`GUEST_IMAGES_ROOT` (twoliter's `/bypass`), and `GUEST_IMAGES` is formatted as buildsys formats
it. Validation rejects an unknown guest, a variant that embeds itself, a cycle, bad install
paths, and an EIF host, as buildsys does.

**Variant outputs:** `pint build variant <v>` builds `//variants/<v>`, `//variants/<v>/migrations`,
and `//variants/<v>/kmodkit`, the three stages twoliter's `variant` target merges, and
`--legacy-layout` unpacks all three into `build/images/<arch>-<v>/<version-full>/`.
`pint build repack <v>` repacks `//variants/<v>` by default; with `--input-dir DIR` it repacks the
images in `DIR` instead (for example a twoliter build), which lowering adds as a `local` source in
the `images` scope, so its contents go into the unique-id. Both skip, with a warning, a variant
whose `supported-arches` leaves out the target arch, as buildsys does.

**Kit note:** the PoC's kit transform builds the OCI kit image in Rust, while twoliter uses
`rpm2kit` plus `ocihelper`/`krane`. Phase 1 keeps the PoC Rust writer (it has no `krane`
dependency). It must reach output parity with `rpm2kit`: the same repodata, OCI labels, and layer
digests for identical inputs, verified by [11](11-testing.md). If parity can't be reached,
`rpm2kit` runs in the container and the result is packed with `ocilot`. `rpm2kit` collects its
layers in a bash associative array keyed by digest, so its manifest lists them in bash's hash
order, not by name; the Rust writer orders its layers the same way
(`transform::kit::bash_assoc_order`, checked against the host's bash), and the exported OCI
archive keeps that order.

## Unique-id inputs

Each transform's `get_unique_id` hashes:

- the `ProjectModel` fields it reads, serialized canonically;
- the artifact ids of every dependency (SDK digest, dependent RPMs, kits);
- `build_scripts::FINGERPRINT`, restricted to the scripts it stages;
- `pint::TOOLS_FINGERPRINT` when `needs_tools` is set;
- `arch`, plus variant attributes for variant-sensitive packages
  (`variant_sensitive` selects `platform`/`runtime`/`family`/`flavor`/full variant).

The package hash inputs are the ones listed in the PoC architecture document, plus the input set
from [06](06-legacy-loader.md#input-sets).

## Module bundling

For each `external-files` entry with `bundle-modules`:

1. A `bundle-modules` transform in `//sdk-open` takes the fetched archive and runs the vendoring
   logic of `docker-go` / `docker-cargo`: `vendor-go-modules` / `vendor-cargo-modules`, the
   scripts buildsys stages for those tools, which do not start docker themselves. Every instance
   of a variant-sensitive package shares the bundle of the shared build.
2. Its output (`bundled-<file>`, or `bundle-output-path`) is an input of the `rpm` transform,
   staged next to the external file. `package.toml` accepts the `bundle-*` options in both
   `external-files` and the `[[package.source]]` form.
3. Its unique-id is the archive sha512, the bundle options, and the script fingerprint. It does
   not depend on network results, which matches twoliter's current trust model.

Using edo's native `cargo-vendor` / `go-vendor` transforms is a later option. It is gated on
differential parity of the vendored trees.

## Sources

| Kind | Purpose | Origin |
|---|---|---|
| `kit-image` source + vendor | external kits, with metadata check | PoC `src/kit/sources/` |
| `image` (edo core) | SDK image | edo built-in |
| `twoliter-image` | SDK image of a legacy project, verified against its `Twoliter.lock` digest | new ([06](06-legacy-loader.md#twoliterlock)) |
| `image-alias` vendor | edo core's `image` vendor with repository aliases, for a renamed SDK | new |
| lookaside | external files by sha512 with upstream fallback | PoC lookaside plus the buildsys `cache.rs` URL logic |
| local | package directories, `sources/` groups | edo built-in |

## Variant sensitivity

Every package has a shared `rpm` node at `//packages/<p>`, which kits, non-sensitive dependents,
and `pint build package` use. A variant-sensitive package also lowers to one node per distinct
key among the variants that install it, at `//packages/<p>@<key>`. The key is the package's
own sensitivity key, extended with `+<key>` for each dependency instance whose key differs
(`//packages/p@aws+aws-dev` for a platform-sensitive `p` that requires a family-sensitive
package). Variants, and keyed instances, depend on each package's instance for that variant.

Keyed instances build for their variant: the `rpm` config carries a `variant-scope` with the
variant's RPM macros and bconds for the package's sensitivity (`Variant::rpm_macros`). A
`platform`, `runtime`, `family`, or `flavor` sensitivity gets only that dimension's
`%_cross_variant_<dim>` macro and `%bcond_without <value>_<dim>`; `variant-sensitive = true` gets
everything `rpm-macros-and-bconds` writes, image-feature bconds included. A composite `+` key
selects inputs only, not macros. The bconds start the staged spec, which `rpmbuild-prepare`
appends the package's spec to, and the macros are appended to `.rpmmacros` after
`rpmbuild-prepare`. The shared `//packages/<p>` build stays variant-neutral, so its bconds are
off. buildsys rejects variant-sensitive packages, so twoliter has no equivalent.
