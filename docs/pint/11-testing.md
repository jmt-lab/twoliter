# Testing strategy

pint does not replace twoliter until its output matches twoliter's. Three kinds of test enforce
this.

## 1. Golden model tests

- For each reference project in `tests/projects/*`, check in
  `pint/tests/golden/<project>.model.json`: the serialized `ProjectModel` from the legacy loader.
- Run with `cargo test -p pint`. Regenerate with `PINT_BLESS=1`.
- These catch loader regressions without building anything.
- The tests load copies of the projects with `pint/tests/fixtures/<project>` added: a
  `Twoliter.lock` where a project needs one to load (`external-kit` takes its SDK from it), and a
  `Twoliter.toml` for `guest-images-graph`, a buildsys fixture without one
  (`pint/tests/legacy_loader.rs`).

## 2. Round-trip tests

For each reference project:

```
legacy load -> M1 -> pint::migrate::migrate (in place) -> v3 load -> M2
assert_eq!(M1.normalized(), M2.normalized())
```

`normalized()` clears `origin` and `root`, sorts the unordered lists, makes override paths
relative, and drops the item file (`Cargo.toml` or `package.toml`) from package inputs. This
proves the v3 schema can express everything a legacy project can. A project that does not
validate (the `guest-images-graph` fixture) is refused by `pint migrate`, so its model is
round-tripped through the writer, `write_v3`, alone.

## 3. Differential build tests

Build the same checkout with `twoliter` and `pint --legacy-layout` and compare the outputs:

| Artifact | Comparison |
|---|---|
| RPMs | `rpm -qp --qf` headers (name, version, release minus timestamp, requires, provides), `rpm2cpio` file list with modes and sha256 per file |
| Kit images | OCI manifest layer digests; repodata `primary.xml` package set |
| Variant images | `reprosys compare` (filesystem contents, verity roots, PE/UKI sections, GPT layout) |
| EIF | `eif-builder describe` output and PCRs |
| PCR predictions | `pcrsys` output on both images |
| Migrations / kmodkit | tarball file lists and digests |

Known nondeterminism (timestamps, build ids) is normalized by the comparison tool. Anything else
counts as a failure.

The comparison tool is the `tests/pint-diff` crate. Phase 2 compares what the legacy front-end
builds: RPM headers (`rpm -qp --qf`, with only the dist-tag build timestamp normalized) and
payloads (`rpm2cpio`, each file's mode and sha256), each kit's `primary.xml` package set, its
RPMs, and its OCI archive (the ordered layer digests of each platform's manifest; an archive in
one build only is a difference), and variant images through `reprosys`'s library comparison
(`.qcow2` and `.vmdk` images are converted to raw with `qemu-img` first). Phase 3 adds, in
each variant's image directory: every EIF's `eif-builder describe` summary, with the sha256 of
each section other than METADATA and SIGNATURE (without
`BuildToolVersion`, which names the tool, and the METADATA and SIGNATURE section sizes that
follow from it and from the signature), `pcr-predictions.json`, and the migrations and kmod kit
archives (each member's path, mode, and sha256, or link target) or their `.no-migrations` /
`.no-kmod-kit` markers. A `repack:<variant>` target builds the variant with both tools, then
repacks it with twoliter's `repack-variant` and `pint build repack`. `--sbkeys-profile DIR`
copies one signing profile into both checkouts, in place of any profile of that name they have,
and selects it for both tools, so they sign with the same keys. `pint-diff run`
copies a checkout twice, afresh on every run, builds one copy with twoliter and the other with
`pint build --legacy-layout`, and compares them; `pint-diff compare` compares two built roots,
and fails when nothing was compared.

- `cargo test -p integration-tests -- --ignored pint_diff` runs it for `local-kit` (including
  a repack), `external-kit`, and `guest-images-kit` (x86_64). Variants with Secure Boot need
  `PINT_DIFF_SBKEYS_PROFILE` set to a profile from `sbkeys/generate-local-sbkeys`.
- `make pint-diff REPO=<checkout> [TARGET=<kind>:<name> ...] [ARCH=...]` runs it against an
  external checkout such as `bottlerocket-core-kit` or `bottlerocket-kernel-kit`; the default
  target is every kit. `SBKEYS_PROFILE=<dir>` passes `--sbkeys-profile`.
- `make pint-diff-nightly REPO=<bottlerocket> SBKEYS_PROFILE=<dir> ARCH=<arch>` runs the
  representative variant set of the nightly tier (`PINT_DIFF_NIGHTLY_VARIANTS`).

### Tiers

- **Per PR (CI):** golden and round-trip tests, plus differential builds of `tests/projects/local-kit`
  and `external-kit` for x86_64.
- **Nightly:** differential builds of `bottlerocket-kernel-kit`, `bottlerocket-core-kit`, and a
  representative set of `bottlerocket` variants (one aws-k8s, one metal, one vmware, one EIF,
  one UKI) on x86_64 and aarch64.
- **On edo bumps (D2):** the full nightly set is required before merge.

## 4. Script contract tests

The existing shell tests (`test_partyplanner.sh`, `test_rpm2eif_args.sh`, ...) move with the
scripts into `tools/build-scripts/tests/` and keep running. Each transform has an additional
test asserting that the env vars and staged directories it provides match the script's declared
contract ([04](04-build-scripts.md#the-script-contract)).

## 5. No-bindeps guard

CI fails if `cargo tree -p pint` contains any crate from the retired list
([02](02-crate-layout.md#rules-enforced-in-ci)), or if any crate in that tree declares an
artifact dependency on another. The declarations come from `cargo metadata`, so an `artifact`
inherited through `workspace = true` counts.
