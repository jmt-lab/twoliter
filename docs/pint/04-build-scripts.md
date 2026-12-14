# Shared build scripts

## Problem

`twoliter/embedded/` holds about 8000 lines of bash, Dockerfile, specs, and data. The PoC
*copied* `rpm2img`, `imghelper`, `partyplanner`, and `guest-images-helper` into its own tree
(`src/variant/rpm2img/*.sh`), and they have already drifted. Today `twoliter/embedded/rpm2img`
is 948 lines against 760 in the PoC copy, and `imghelper` is 1259 against 981. Forks like this
do not converge.

## Design: `tools/build-scripts` crate

A data-only crate that is the single source of truth for every script and asset.

```
tools/build-scripts/
  Cargo.toml
  build.rs              # computes FINGERPRINT over scripts/, assets/, legacy/
  scripts/              # moved from twoliter/embedded/ (git mv, history preserved)
    rpm2img imghelper partyplanner guest-images-helper
    rpm2eif eif2eif eif-sign-helper img2img
    rpm2kit rpm2kmodkit rpm2migrations
    docker-cargo docker-go ocihelper
    # extracted from build.Dockerfile RUN bodies:
    rpmbuild-prepare rpmbuild-builddep rpmbuild-package rpmbuild-collect   # `rpmbuild`
    builder-group-rpm                                                      # `rpmbuild`
    rpm-local-repo      # sourced: link_rpms, make_local_repo, kit_repo_args
    build-kit                                                              # `kitbuild`
    rpm-macros-and-bconds                                       # `rpm-macros-and-bconds`
    build-metadata-rpm fetch-variant-rpms                                  # `repobuild`
    build-variant-image                                                    # `imgbuild`
    build-migrations                                                  # `migrationbuild`
    build-kmodkit                                                       # `kmodkitbuild`
    repack-variant-image                                                   # `imgrepack`
    # extracted from buildsys's vendoring templates, run by docker-go / docker-cargo:
    vendor-go-modules vendor-cargo-modules                            # `bundle-modules`
    tests/              # moved from twoliter/embedded/tests/; not shipped
  assets/
    builder-group.spec metadata.spec
    waves/*.toml
  legacy/               # twoliter-only, deleted at cutover
    build.Dockerfile build.Dockerfile.dockerignore Makefile.toml
  tests/                # Rust wrappers that run scripts/tests/*.sh under cargo test
  src/lib.rs
```

`src/lib.rs`:

```rust
pub struct Script { pub name: &'static str, pub body: &'static str, pub mode: u32 }
pub const RPM2IMG: Script = /* include_str!("../scripts/rpm2img") */;
// ...
/// Every script and asset, for bulk staging and fingerprinting.
pub fn all() -> &'static [Script];
/// sha256 of every file, computed in build.rs.
pub const FINGERPRINT: &str;
```

The bash test suites live in `scripts/tests/` rather than a `tests/` sibling of `scripts/`, so their
`${SCRIPT_DIR}/../<script>` lookups work unchanged. `embedded-bundle/build.rs` skips that
directory, and a unit test checks that `all()` matches the files on disk.

### Consumers

- **twoliter:** `twoliter/src/tool-crates/embedded-bundle/build.rs` builds its tarball from
  `tools/build-scripts/{scripts,assets,legacy}` instead of `twoliter/embedded/`. The runtime
  layout under `build/tools/` stays the same, so twoliter's behavior does not change.
- **pint:** transforms stage only the scripts they need, by constant, into the environment's
  `bin/`.

## Extracting `build.Dockerfile` logic

`build.Dockerfile` has inline `RUN` bodies that are themselves build logic: rpmbuild flags,
macros and bconds, module-signing defines, repo creation. The PoC reimplemented these in Rust
(`src/rpm/package.rs`). To keep a single source:

1. Move each substantive `RUN` body into a script under `scripts/`: `rpmbuild-package`,
   `fetch-variant-rpms`, `rpm-macros-and-bconds`, and so on (the list above). Command chains
   are copied verbatim, so the scripts do not add `set -u`/`pipefail`.
2. `build.Dockerfile` keeps its `FROM`, `COPY`, mount, and twoliter-only scaffolding and calls
   the script. The scaffolding is `pipesys link`, `rm -rf /output/*`, the `chown` to
   `BUILDER_UID`, `rm /output /bypass`, the advisory-checker call, secret mounts, and the
   `echo ${NOCACHE}` / `touch /tmp/.${NOCACHE}` that bust the cache key.
3. Directories that differ between twoliter (`/bypass/build/...`) and pint are flags
   (`--rpms-dir`, `--kits-dir`, `--external-kits-dir`, `--output-dir`, ...). Everything else
   is the env vars the stage already has. twoliter runs rpmbuild under `unplug` by setting
   `RPMBUILD_WRAPPER`; pint leaves it empty.
4. The pint transforms call the same scripts with the same env vars.

`scripts/tests/test_flag_mapping.sh` pins the argv that the image, kit, and rpmbuild scripts
produce for representative environments.

Exit criterion: twoliter build outputs are unchanged (verified with [11](11-testing.md)).

## The script contract

Every script that pint runs has a documented contract, kept as a header comment block in the
script and mirrored in a test:

- **Inputs:** env vars (for example `ARCH`, `VARIANT`, `VERSION_ID`, `BUILD_ID`, `IMAGE_NAME`,
  `PROJECT_VENDOR`, `UKI_IMAGE`, ...) and staged directories (`rpms/`, `kits/<vendor>/<name>/<arch>/`,
  `bin/`, ...).
- **Outputs:** files written to a declared output directory.
- **Tools:** required executables, either from the SDK or provided by the pint multicall
  ([03](03-multicall-tools.md)).

A transform owns exactly one contract. Changing a contract means updating the script, its
twoliter caller, and its pint transform in the same PR.

## Porting to Rust (D9)

Scripts stay as primitives. A script may be replaced by Rust only when:

1. the Rust implementation satisfies the same contract;
2. differential tests ([11](11-testing.md)) show identical outputs on the reference projects;
3. twoliter is retired, or twoliter is switched to call the Rust version through
   `pint tool <name>`.

Nobody plans ports up front. Candidates are judged by bug rate and testability, with
`partyplanner` (pure layout arithmetic) as the most likely first one.
