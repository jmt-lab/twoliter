# Rebasing pint onto upstream `develop`

The `pint` branch lives in the `jmt-lab` fork while legacy twoliter keeps changing upstream in
`bottlerocket-os/twoliter`. To pick up those changes, rebase the pint stack onto upstream
`develop` with `jj rebase` and let jj record the conflicts in the rebased changes. This guide is
for the agent that resolves those conflicts afterwards.

**The rule:** develop decides *behavior*, pint decides *where code lives*. Every bug fix and
feature from develop must survive with its behavior unchanged, and it must land where pint now
keeps that logic. Never resolve a conflict by taking one side of a moved file wholesale. pint's
side of a moved file is "deleted", so taking it silently drops the upstream fix. develop's side
brings back a file at a path pint no longer builds.

## 1. How jj shows these conflicts

pint moved a lot of code in phase 0 (see the [path map](#3-path-map)). jj does not track
renames, so when develop edits a file at a path pint moved:

- jj reports a **modify/delete conflict at the old path**. `jj resolve --list` shows
  `2-sided conflict including 1 deletion`, and the file comes back at the old path holding only
  conflict markers.
- The file at the **new path has pint's content without develop's edit**. Nothing flags that
  path. The conflict at the old path is your only signal.
- Files that develop **adds** under a moved directory don't conflict at all. They just appear
  at the old path. See [step 6](#6-audit-for-changes-that-did-not-conflict).

jj 0.46 writes conflicts in the `diff` marker style. In a rebase, the `%%%%%%%` block is
develop's change (base to rebase destination), and the `+++++++` block is pint's snapshot
(rebased revision):

```
<<<<<<< conflict 1 of 1
%%%%%%% diff from: moqslypm 9d511bbf "base" (parents of rebased revision)
\\\\\\\        to: nwnomvvp eddd9fb6 "upstream" (rebase destination)
-l
+L
 m
+++++++ qvozxtku c4ef9dc4 "ours" (rebased revision)
l
M
ours
>>>>>>> conflict 1 of 1 ends
```

To resolve a block, apply the `%%%%%%%` diff to the `+++++++` text, then delete every marker
line. In a modify/delete conflict, the `+++++++` block is empty, because pint deleted the old
path. Port the diff to the new path instead (see [step 5](#5-resolve-bottom-up)).

Each conflict first appears in the pint change that caused it, and every descendant inherits
it. For example, a develop edit to `twoliter/embedded/rpm2img` conflicts in the change that
moved `twoliter/embedded/` to `tools/build-scripts/`. Resolve it there, and the descendants
rebase cleanly.

## 2. Before the rebase

Agents: run every `jj` command with `--no-pager`, and give messages with `-m`. Never use
`jj resolve` without `--list` (it is interactive), and never use `jj squash -i`.

```bash
jj --no-pager st                                    # must be clean
jj --no-pager git remote list                       # add upstream if missing:
jj git remote add upstream https://github.com/bottlerocket-os/twoliter.git
jj git fetch --remote upstream
```

`develop@origin` is the fork's `develop`. Rebase onto `develop@upstream`, or onto a local
`develop` bookmark that you have moved to it. The commands below write the target as `DEST`.

The `pint` bookmark must point at the **top** of the stack, and the stack must hold only work
that belongs on pint:

```bash
DEST=develop@upstream
jj --no-pager log -r "$DEST..pint"                  # the changes that will move
jj --no-pager log -r "pint:: ~ pint"                # anything above pint is NOT moved by -b pint
jj bookmark move pint --to <top-of-stack>           # if needed
```

Record the old fork point and the operation id. You need them for the inventory and for undo:

```bash
OLD_BASE=$(jj --no-pager log --no-graph -r "heads(::pint & ::$DEST)" -T 'commit_id')
jj --no-pager op log -n 1                           # note the id for `jj op restore`
```

Write down what develop changed in the areas pint moved. This list drives steps 5 and 6:

```bash
jj --no-pager log -r "$OLD_BASE..$DEST" --no-graph -T 'commit_id.short() ++ " " ++ description.first_line() ++ "\n"'
jj --no-pager diff --from "$OLD_BASE" --to "$DEST" --name-only \
  | grep -E '^(twoliter/embedded/|twoliter/src/(project/|schema_version\.rs|compatibility\.rs|docker/|common\.rs|test/data/|tool-crates/embedded-bundle/)|tools/(ukisys|eif-builder|pcrsys|reprosys|pubsys|pubsys-setup|advisory-checker)/src/main\.rs|tools/buildsys/src/(main|cache|spec|project)\.rs|tools/oci-cli-wrapper/|Cargo\.(toml|lock))'
```

## 3. Path map

When develop touches a path on the left, port its change to the right-hand side.

### Scripts and assets (`tools/build-scripts`)

| develop path | pint path |
|---|---|
| `twoliter/embedded/{docker-cargo,docker-go,eif2eif,eif-sign-helper,guest-images-helper,img2img,imghelper,ocihelper,partyplanner,rpm2eif,rpm2img,rpm2kit,rpm2kmodkit,rpm2migrations}` | `tools/build-scripts/scripts/<same name>` |
| `twoliter/embedded/{builder-group,metadata}.spec`, `twoliter/embedded/waves/*` | `tools/build-scripts/assets/…` |
| `twoliter/embedded/{build.Dockerfile,build.Dockerfile.dockerignore,Makefile.toml}` | `tools/build-scripts/legacy/…`, but see [Dockerfile RUN bodies](#dockerfile-run-bodies) |
| `twoliter/embedded/tests/*.sh` | `tools/build-scripts/scripts/tests/*.sh` |
| `twoliter/src/tool-crates/embedded-bundle/tests/*.rs` | `tools/build-scripts/tests/*.rs`, with `scripts/tests/` paths |
| `copy_file(...)` list in `embedded-bundle/build.rs` | no list any more: the build walks the directories. A new file needs a `script!` line and an `ALL` entry in `tools/build-scripts/src/lib.rs` (`all_matches_disk` fails otherwise) and an entry in `test_install_tools` (`twoliter/src/tools.rs`) |

### Dockerfile RUN bodies

pint moved the logic out of these `build.Dockerfile` stages into scripts. A develop edit inside
one of these RUN bodies goes into the script. An edit to the scaffolding around it stays in
`tools/build-scripts/legacy/build.Dockerfile`.

| Stage / RUN (develop) | Script |
|---|---|
| `rpmbuild`: `.rpmmacros`, spec assembly, moving sources | `rpmbuild-prepare` |
| `rpmbuild`: builder-group spec + `rpmbuild` | `builder-group-rpm` |
| `rpmbuild`: link RPMs, `createrepo_c`, kit repos, `dnf builddep`, copy sources | `rpmbuild-builddep` (+ `rpm-local-repo`) |
| `rpmbuild`: `BUILD_ID_TIMESTAMP` check, signing defines, `rpmbuild -bb` | `rpmbuild-package` |
| `rpmbuild`: drop builder-group, copy and remove RPMs | `rpmbuild-collect` |
| `kitbuild`: `rpm2kit` call | `build-kit` |
| `rpm-macros-and-bconds` | `rpm-macros-and-bconds` |
| `repobuild`: metadata RPM | `build-metadata-rpm` |
| `repobuild`: link RPMs, repos, `dnf install --downloadonly`, sbom split | `fetch-variant-rpms` (+ `rpm-local-repo`) |
| `imgbuild`: `rpm2eif` / `rpm2img` dispatch and flag mapping | `build-variant-image` |
| `migrationbuild` | `build-migrations` |
| `kmodkitbuild` | `build-kmodkit` |
| `imgrepack`: `eif2eif` / `img2img` dispatch | `repack-variant-image` |

These stay in the Dockerfile: `pipesys link`, `rm -rf /output/*`, the `chown` to `BUILDER_UID`,
`rm /output` / `rm /bypass`, the advisory-checker call, `--mount` lines (secrets included),
`ARG`/`ENV`, `echo ${NOCACHE}` / `touch /tmp/.${NOCACHE}`, and `RPMBUILD_WRAPPER=…unplug`.

How to port each kind of change ([04](04-build-scripts.md#extracting-builddockerfile-logic)):

- **Copy command chains verbatim.** Keep every `&&` and `;`. Don't add `set -u` or `pipefail`,
  and don't quote words that were unquoted (use a `# shellcheck disable=` instead).
- **New `ARG`/`ENV` read by a moved body:** declare the `ARG` in the Dockerfile stage as develop
  does. The script inherits it from the environment. Add it to the script's `Inputs:` header.
- **A new path under `/bypass`, `/output`, `/local`, or `/home/builder/rpmbuild`:** add a
  `--flag=` to the script (`expr` option loop, `:?` required check, header entry), and pass the
  twoliter path from the Dockerfile.
- **A new flag to `rpm2img`/`rpm2eif`/`img2img`/`eif2eif`/`rpm2kit`/`rpmbuild`:** add it to the
  script, and add or extend a case in `scripts/tests/test_flag_mapping.sh`.
- **A brand-new RUN body:** leave it inline if it is twoliter-only scaffolding. Extract it if
  pint will need it, following the rules above, and add it to the doc 04 list.

### Project model (`tools/twoliter-project`)

| develop path | pint path |
|---|---|
| `twoliter/src/project/mod.rs` | `tools/twoliter-project/src/lib.rs` |
| `twoliter/src/project/{lock,migrate}/…`, `vendor.rs` | `tools/twoliter-project/src/{lock,migrate}/…`, `vendor.rs` |
| `twoliter/src/{schema_version,compatibility}.rs` | `tools/twoliter-project/src/…` |
| `twoliter/src/docker/{mod,image}.rs` | `tools/twoliter-project/src/docker/…` (twoliter has no `docker` module any more) |
| `mod fs` in `twoliter/src/common.rs` | `tools/twoliter-project/src/fs.rs`; `common.rs` only re-exports it |
| `twoliter/src/test/data/{Twoliter-invalid-version.toml,Release-*.toml,override/}` | `tools/twoliter-project/tests/data/` |
| `twoliter/src/test/data/Twoliter-1.toml` | copied: update **both** |

Translate these while you port:

| develop code | pint code |
|---|---|
| `crate::project::X` (inside the moved code) | `crate::X` |
| `crate::common::fs` (inside the moved code) | `crate::fs` |
| `crate::project::…` (in `twoliter/src/cmd/*`) | `twoliter_project::…` |
| `crate::test::{data_dir, projects_dir}` (project tests) | `crate::test_data::…` |
| `image_tool: &ImageTool`, `ImageTool::from_builtin_krane()` in lock code | `resolver: &dyn ImageResolver`, passed in by the caller |
| `image_tool.get_manifest(uri)` | `canonical_manifest(resolver, uri)` (canonicalization is owned here) |
| `image_tool.get_config(uri)?.labels`, `ConfigView` | `resolver.get_config_labels(uri)?`, `HashMap<String, String>` |
| `oci_cli_wrapper::DockerArchitecture` | `lock::views::Architecture` |
| `project.load_lock::<L>()`, `.fetch(arch)`, `.create_lock()` | `…(&KraneResolver::builtin())`, `.fetch(&resolver, arch)` |
| internal `ImageResolver` struct (lock/image.rs) | `DependencyResolver` (the trait owns the name) |

- If develop needs a **new registry operation**, add a method to the `ImageResolver` trait
  (`tools/twoliter-project/src/resolver.rs`), and implement it in `KraneResolver`
  (`twoliter/src/project_resolver.rs`). twoliter-project must never depend on
  `oci-cli-wrapper` or `krane`.
- If twoliter's `cmd/*` starts using a new item, make that item `pub` in twoliter-project.
- Schema-version 3 belongs to pint. If develop introduces its own schema-version 3, stop and
  ask: `ensure_not_pint_project` in `migrate/parser.rs` would collide with it.

### Tool entry points

| develop path | pint path |
|---|---|
| `tools/{ukisys,reprosys,pubsys,pubsys-setup,advisory-checker}/src/main.rs` | `src/lib.rs`. `main.rs` is only `fn main() -> ExitCode { <crate>::run(std::env::args_os()) }` |
| `tools/{eif-builder,pcrsys}/src/main.rs` | `src/cli.rs` |

These conflict as content conflicts in `main.rs`, because pint rewrote it to a few lines. Port
develop's hunks to `lib.rs`/`cli.rs`, and put the five-line `main.rs` back. Translate as you go:

- `Args::parse()` becomes `Args::try_parse_from(args).unwrap_or_else(|e| e.exit())`.
- `process::exit(n)` becomes `return ExitCode::from(n)`, threaded out through `run`.
- `#[tokio::main]` becomes the runtime built inside `run`. Drop the runtime before reporting,
  as the existing code does.
- `#[snafu::report]` becomes `snafu::Report::from(result).report()`.
- New `mod` declarations go in `lib.rs`.

Check the `--help` and exit codes of every tool you touch.

### buildsys

| develop code | pint code |
|---|---|
| `tools/buildsys/src/{spec,project}.rs` (+ `error.rs`) | `tools/buildsys/src/inputs/{spec,project}.rs` |
| `println!("cargo:rerun-if-…")` in `build_package`/`build_kit`/`build_variant` | computed in `inputs.rs` (`common_inputs`, `package_inputs`, `variant_inputs`), printed by `main.rs` in the same order |
| `extract_file_name`, path check, lookaside URL building in `cache.rs` | `lookaside.rs` (`url_file_name`, `external_file_name`, `lookaside_url`) |
| new dependency in `tools/buildsys/Cargo.toml` | used only by the bin (`main`, `builder`, `cache`, `gomod`, `rustmod`, `vendormod`, `signing_key`, `args`)? Make it `optional = true` and list it in the `cli` feature. Used by the library? Keep it a normal dependency. |

A new rerun directive changes the input set that pint depends on, so add it to `inputs.rs`,
not to `main.rs`.

### Workspace files

- **`Cargo.toml`:** take both sides. Keep develop's version bumps and new members, plus pint's
  members (`tools/build-scripts`, `tools/twoliter-project`) and their `[workspace.dependencies]`
  entries.
- **`Cargo.lock`:** don't merge it by hand. Take develop's lock, then let cargo add pint's
  crates without bumping anything else:

  ```bash
  jj restore --from "$DEST" Cargo.lock
  cargo metadata --format-version 1 >/dev/null     # rewrites only what the workspace needs
  ```

  Do not run `cargo update`.
- **`docs/pint/*`:** pint's side.

## 4. Rebase

```bash
jj rebase -b pint -o "$DEST"
jj --no-pager log -r "$DEST..pint" -T 'change_id.short() ++ " " ++ if(conflict, "CONFLICT ", "") ++ description.first_line() ++ "\n"' --no-graph
```

`-b pint` moves every change in `$DEST..pint`. If the stack has a root you want to leave behind,
use `-s <first change to move>` instead. The rebase always succeeds. Conflicts are recorded in
the changes, not raised as errors.

## 5. Resolve bottom-up

Always fix the **oldest** conflicted change first. Its resolution flows into the descendants,
which often clears or shrinks their conflicts.

```bash
jj --no-pager log -r "conflicts() & ($DEST..pint)" --no-graph -T 'change_id.short() ++ " " ++ description.first_line() ++ "\n"'
X=<oldest change id from the list>
jj new "$X"                                         # resolution goes in a child, so it is reviewable
jj --no-pager resolve --list
```

For each listed file:

1. **Find develop's intent.** Read the commit that changed the file
   (`jj --no-pager log -r "$OLD_BASE..$DEST" --no-graph -T '…' -- <old path>`, then
   `jj --no-pager show <commit>`). Know what the fix or feature does before you move it.
2. **Content conflict** (both sides present): merge the blocks as described in
   [section 1](#1-how-jj-shows-these-conflicts), then apply the translations from the path map.
3. **Modify/delete conflict** (`including 1 deletion`): port develop's diff to the new path, then
   delete the file at the old path. For a pure rename, rewrite the paths in the patch and apply
   it to the working copy. This repo is colocated, and `git apply` only touches the working
   tree:

   ```bash
   jj --no-pager diff --git --from "$OLD_BASE" --to "$DEST" -- twoliter/embedded/rpm2img \
     | sed 's#\([ab]\)/twoliter/embedded/#\1/tools/build-scripts/scripts/#g' > /tmp/port.patch
   git apply --reject /tmp/port.patch                # failed hunks land in *.rej
   rm twoliter/embedded/rpm2img                       # the conflicted old path
   ```

   If a hunk lands in a `*.rej` file, apply it by hand, then delete the `.rej`. If the target is
   a different shape (a Dockerfile RUN body, a tool `main.rs`, buildsys `cache.rs`), use the patch
   as a reading aid and make the change in the target file by hand.
4. Run `jj --no-pager resolve --list` again until it is empty. Then run
   `grep -rn '^<<<<<<<\|^>>>>>>>' <files>` to make sure no markers are left.
5. Build the crates you touched (`cargo build -p …`) before moving on. A resolution that doesn't
   compile only spreads into the descendants.

```bash
jj squash                                           # fold the resolution into $X
jj --no-pager log -r "conflicts() & ($DEST..pint)"  # repeat with the next oldest
```

If a later change still conflicts on a file you already fixed, it is usually because that change
also edited the file (for example, C2 rewrote `build.Dockerfile`, which C1 had moved). Resolve
it the same way, in that change.

## 6. Audit for changes that did not conflict

Some develop changes that pint must pick up don't conflict:

```bash
# Nothing may exist at a moved path. Anything here is a develop addition that needs porting.
ls twoliter/embedded twoliter/src/project twoliter/src/docker/*.rs \
   twoliter/src/schema_version.rs twoliter/src/compatibility.rs \
   twoliter/src/tool-crates/embedded-bundle/embedded \
   twoliter/src/tool-crates/embedded-bundle/tests 2>/dev/null
```

- New scripts or assets go under `tools/build-scripts/{scripts,assets}`. Register them as
  described in [section 3](#scripts-and-assets-toolsbuild-scripts).
- A new `twoliter/src/project/*.rs` is an orphan, because `project/mod.rs` is gone. It compiles
  silently as dead weight, so move it into twoliter-project.
- New `twoliter/src/test/data/*` files used by project tests belong in
  `tools/twoliter-project/tests/data/`.
- Go through the inventory from [step 2](#2-before-the-rebase) one entry at a time, and check
  that each develop change is present at its pint location:
  `jj --no-pager diff --from "$OLD_BASE" --to "$DEST" -- <old path>` against the new file.

## 7. Verify

Run all of these on the top of the stack, and also on each change you resolved
(`jj new <id>`, run, `jj abandon`), so that every change in the stack builds:

```bash
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --workspace --no-fail-fast                 # appinventory and friends need docker
cargo test -p build-scripts                           # all_matches_disk, flag mapping, bash suites
cargo test -p twoliter tools::test_install_tools
cargo build -p buildsys --lib --no-default-features
cargo tree -p buildsys --no-default-features -e normal | grep pipesys            # must be empty
cargo tree -p twoliter-project | grep -E 'krane|oci-cli-wrapper|pipesys|unplug|include-env'  # must be empty
shellcheck -x -P tools/build-scripts/scripts tools/build-scripts/scripts/* tools/build-scripts/scripts/tests/*.sh
jj --no-pager log -r "conflicts() & ($DEST..pint)"   # must be empty
```

When the rebase brought in Dockerfile or script changes, also run twoliter's integration tests
(`tests/integration-tests`, `-- --include-ignored`) on a host with Docker, and check that a
`tests/projects/local-kit` build still works.

## 8. Undo

Nothing here is pushed until you push. To start over:

```bash
jj --no-pager op log -n 20
jj op restore <operation id recorded in step 2>
```

## 9. Report

When you finish, list:

- the develop range (`$OLD_BASE..$DEST`);
- every develop change you ported, with its old and new location;
- anything you could not port or verify, and why.

Do not push. The user moves bookmarks and pushes.
