# edo feature spec: pluggable lock store and lock modes

> **How to use this document.** This is a self-contained specification prompt for implementing
> a feature in [awslabs/edo](https://github.com/awslabs/edo). File references are against edo
> commit `1d194a6`. It does not depend on the other two edo features.

## Background

pint must build **legacy** Bottlerocket projects without modifying them
([06-legacy-loader](06-legacy-loader.md)). Those projects pin their SDK and kit image digests in
a `Twoliter.lock` file with its own format. Legacy twoliter and pint must be able to operate on
the same checkout. That means pint must:

- use the digests in `Twoliter.lock` as the resolution result, without re-resolving;
- **never** create `edo.lock.json` in a legacy project root;
- on `pint update`, run edo's resolver and write the result back **as `Twoliter.lock`**;
- in CI, fail when the lock is missing or stale, instead of silently resolving.

pint's v3 projects use edo's native `edo.lock.json`, but pint wants to choose its location (for
example `build/pint/edo.lock.json` when testing side by side).

## Current behavior

In `crates/edo/src/context/builder.rs`:

- `Project::calculate_digest` (line ~53) hashes the serialized `requires` table.
- `Project::build(ctx, error_on_lock)` (line ~102):
  - reads `self.project_path.join("edo.lock.json")` (line ~148);
  - if the digest matches, it reuses the lock content (`Addr -> Element`) via
    `schema.add_source`;
  - if the digest differs and `error_on_lock` is set, it fails with `DependencyChange`;
  - otherwise it resolves (vendors → `Resolver` → `vendor.resolve`), then **always writes**
    `project_path.join("edo.lock.json")` (line ~256).
  - If the file is **missing**, it resolves and writes even when `error_on_lock` is set.
- `crates/edo/src/context/lock.rs`: `Lock { digest, refs: BTreeMap<Addr, Element> }`, with a
  public `new`, `content`, and `content_mut`.
- `Context::init_with_cancellation` (`crates/edo/src/context/mod.rs` line ~120) sets
  `project_dir = current_dir()`, with no override.

The hard-coded path, the unconditional write, and missing-lock-in-locked-mode resolving
silently all block pint.

## Goal

Lock persistence goes behind a trait with a file-based default, and lock behavior is controlled
by an explicit mode. Existing edo CLI behavior stays the same by default.

## Requirements

1. **`LockStore` trait** (`crates/edo/src/context/lock.rs`):
   ```rust
   #[async_trait]
   pub trait LockStore: Send + Sync {
       /// Load a previously stored lock. `Ok(None)` means none exists.
       async fn load(&self) -> Result<Option<Lock>>;
       /// Persist a freshly resolved lock.
       async fn store(&self, lock: &Lock) -> Result<()>;
       /// Human-readable location for messages, e.g. a path.
       fn describe(&self) -> String;
   }
   ```
   - `FileLockStore { path: PathBuf }` is the default implementation, with exactly today's JSON
     format.
   - `MemoryLockStore` (with `Arc<Mutex<Option<Lock>>>`) is used for tests and by callers who
     translate formats themselves.
2. **`LockMode`**:
   ```rust
   pub enum LockMode {
       /// Today's default: reuse if fresh, otherwise resolve and store.
       Auto,
       /// Reuse if fresh; error if stale; resolve and store if missing (today's error_on_lock=true).
       Locked,
       /// Reuse if fresh; error if stale OR missing. Never resolves.
       Frozen,
       /// Always resolve and store, ignoring any existing lock.
       Update,
       /// Reuse if fresh; otherwise resolve in memory and never store.
       ReadOnly,
   }
   ```
3. **Options plumbing.** Replace the `error_on_lock: bool` parameter with a `ProjectOptions`:
   ```rust
   pub struct ProjectOptions {
       pub mode: LockMode,
       pub store: Option<Arc<dyn LockStore>>, // None => FileLockStore(project_path/edo.lock.json)
   }
   ```
   - `Project::load_with(path, ctx, opts)` and `Project::build_with(ctx, opts)` take the options.
   - The existing `load(path, ctx, error_on_lock)` / `build(ctx, error_on_lock)` stay as thin
     wrappers (`true → Locked`, `false → Auto`) so current callers don't change.
   - `Context::load_project` gets a `load_project_with(opts)` sibling.
4. **Digest access.** Make the digest available to stores and callers:
   ```rust
   impl Project { pub fn requirements_digest(&self) -> Result<String>; }
   impl Schema  { pub fn requires(&self) -> &BTreeMap<Addr, Requirement>; } // already exists; confirm public
   ```
   An external store (pint's `Twoliter.lock` adapter) can then build a `Lock` whose digest
   matches the current requirements when its own lock is consistent.
5. **Freshness check.** The rule stays in edo: a loaded lock is *fresh* iff
   `lock.digest() == requirements_digest()` **and** every key in `requires` is present in
   `lock.content()`. A lock missing an entry is *stale* (today this is a hard
   `MalformedLock` error); `Frozen` and `Locked` report the missing addrs.
6. **Store only when resolution ran**, and only in `Auto`, `Locked` (missing case), and `Update`
   modes. `ReadOnly` and `Frozen` never call `store`.
7. **Resolution result visibility.** After `build_with`, callers can read the effective lock
   through `Context::resolved_lock() -> Option<Lock>` (a clone), whichever path produced it.
   pint uses this in `ReadOnly` mode to show what changed without writing.
8. **Explicit project directory.** `Context::init_with_options(ContextOptions { project_dir: Option<PathBuf>, state_dir: Option<PathBuf>, .. })`
   replaces `current_dir()` when `project_dir` is set. The existing `init`/`init_with_cancellation`
   keep their behavior.
9. **Error messages** name `store.describe()` and the mode, for example:
   `lock at build/pint/edo.lock.json is stale (mode=frozen); run with --update`.
10. **CLI.** The edo CLI gains `--lock-mode <auto|locked|frozen|update|read-only>` and
    `--lock-file <path>`. The existing `--locked` (or equivalent) maps to `Locked`.

## Non-goals

- Changing the `edo.lock.json` format.
- Partial or targeted re-resolution of individual requirements. (Possible later as
  `LockMode::UpdateOnly(Vec<Addr>)`; keep `LockMode` `#[non_exhaustive]`.)
- Lock merging across multiple stores.

## Implementation outline

1. Add `LockStore`, `FileLockStore`, `MemoryLockStore`, `LockMode`, and `ProjectOptions` in
   `context/lock.rs` (or `context/lock/` if it grows).
2. Refactor `Project::build` into one decision function, unit-tested against a table of
   (mode, lock state) → action:
   ```rust
   fn decide(mode, loaded: LockState /* Missing | Fresh | Stale */) -> Action /* Reuse | Resolve{store: bool} | Error */
   ```
3. Route the existing read and write through `FileLockStore`, and keep the `bool` wrappers.
4. Add `Context::resolved_lock`, `ContextOptions`, `init_with_options`, and the CLI flags.
5. Update the docs: a "Locking" section with the mode table.

## Decision table (must be implemented and tested exactly)

| Mode | Missing | Fresh | Stale |
|---|---|---|---|
| `Auto` | resolve + store | reuse | resolve + store |
| `Locked` | resolve + store | reuse | **error** |
| `Frozen` | **error** | reuse | **error** |
| `Update` | resolve + store | resolve + store | resolve + store |
| `ReadOnly` | resolve (no store) | reuse | resolve (no store) |

## Acceptance tests

- **Unit:**
  - the `decide` table, all 15 cells;
  - freshness: a digest match with a missing addr counts as stale;
  - `FileLockStore` round-trip produces byte-identical JSON to today's output;
  - the `bool` wrappers map to `Auto`/`Locked`.
- **Integration, using a fake vendor (`crates/edo/src/source/resolver.rs` tests already define
  `FakeVendor`):**
  - `ReadOnly` with no lock resolves, and no file is created anywhere;
  - `Frozen` with no lock fails without calling the vendor;
  - with a `MemoryLockStore` pre-seeded with a fresh lock, the vendor's `resolve` is never
    called;
  - `Update` calls `store` exactly once;
  - a custom `--lock-file` path is honored, and the project root stays untouched;
  - `Context::resolved_lock()` returns the same content in the reuse and resolve paths.
- **Compatibility:** the existing builder tests (for example the `edo.lock.json` reading test at
  `builder.rs` line ~617) pass unchanged through the wrappers.

## How pint uses this

- **Legacy projects:** `TwoliterLockStore` implements `LockStore`.
  - `load()` reads `Twoliter.lock` through `twoliter-project`, verifies it against `Twoliter.toml`
    with twoliter's rules, and translates each SDK and kit entry into the `Element` that pint's
    `image` / `kit-image` vendors would have produced. It stamps the lock with
    `requirements_digest()` only when that verification passes; otherwise it returns a
    stale-digest lock.
  - `store()` translates back and writes `Twoliter.lock` in twoliter's format.
  - Modes: `pint build` uses `Frozen` (matching twoliter's locked behavior), and `pint update`
    uses `Update`.
- **v3 projects:** `FileLockStore` at `<root>/edo.lock.json` (or `build/pint/edo.lock.json` in
  side-by-side testing). `pint build` uses `Locked`, `pint build --frozen` uses `Frozen`, and
  `pint update` uses `Update`.
- `pint debug lock` uses `ReadOnly` plus `resolved_lock()` to show the resolution that would be
  written.
