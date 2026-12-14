#!/usr/bin/env bash
#
# Runs vendor-go-modules and vendor-cargo-modules against a small archive, with
# stub `go` and `cargo` first on PATH, for an empty and a set `--module-dir=`.
#
# Run from the repo root via `bash tools/build-scripts/scripts/tests/test_vendor_modules.sh`.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SCRIPTS="${SCRIPT_DIR}/.."

WORK="$(mktemp -d)"
trap 'rm -rf "${WORK}"' EXIT

BIN="${WORK}/bin"
mkdir -p "${BIN}"
cat > "${BIN}/go" <<'STUB'
#!/usr/bin/env bash
if [[ "$1" == "mod" || "$1" == "work" ]] && [[ "$2" == "vendor" ]]; then
  mkdir -p vendor && touch vendor/modules.txt
fi
STUB
cat > "${BIN}/cargo" <<'STUB'
#!/usr/bin/env bash
if [[ "$1" == "vendor" ]]; then
  mkdir -p vendor && touch vendor/crate
  echo '[source.vendored-sources]'
fi
STUB
chmod +x "${BIN}/go" "${BIN}/cargo"
export PATH="${BIN}:${PATH}"

failures=0

# check NAME SCRIPT MODULE_DIR EXPECTED_ENTRY_REGEX
check() {
  local name="$1" script="$2" mod_dir="$3" expected="$4"
  local dir="${WORK}/${name}"
  mkdir -p "${dir}/src-1.0/sub"
  tar czf "${dir}/src-1.0.tar.gz" -C "${dir}" src-1.0
  rm -rf "${dir}/src-1.0"
  if (cd "${dir}" && "${SCRIPTS}/${script}" --archive=src-1.0.tar.gz \
      "--module-dir=${mod_dir}" --output=bundled.tar.gz >/dev/null) \
    && tar tzf "${dir}/bundled.tar.gz" | grep -qE "^${expected}$"; then
    echo "ok: ${name}"
  else
    echo "FAIL: ${name}"
    failures=$((failures + 1))
  fi
}

check go-top-level vendor-go-modules "" "src-1.0//?vendor/modules.txt"
check go-module-dir vendor-go-modules "src-1.0/sub" "src-1.0/sub/vendor/modules.txt"
check cargo-top-level vendor-cargo-modules "" "vendor/crate"
check cargo-module-dir vendor-cargo-modules "src-1.0/sub" ".cargo/config.toml"

if (( failures > 0 )); then
  echo "${failures} case(s) failed"
  exit 1
fi
echo "all vendor-modules cases passed"
