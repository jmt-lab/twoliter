#!/usr/bin/env bash
#
# Checks the argv that the scripts extracted from build.Dockerfile hand to the
# tools they wrap, for representative combinations of their environment.
#
# Each script under test is copied into a scratch directory next to stub
# `rpm2img`/`rpm2eif`/`img2img`/`eif2eif`/`rpm2kit` siblings, and a stub
# `rpmbuild` is put first on PATH. Every stub records its argv one argument
# per line, so the assertions see exact word boundaries.
#
# Run from the repo root via `bash tools/build-scripts/scripts/tests/test_flag_mapping.sh`.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SCRIPTS="${SCRIPT_DIR}/.."

WORK="$(mktemp -d)"
trap 'rm -rf "${WORK}"' EXIT

BIN="${WORK}/bin"
mkdir -p "${BIN}"
for script in build-variant-image repack-variant-image build-kit rpmbuild-package; do
  cp "${SCRIPTS}/${script}" "${BIN}/${script}"
done
for stub in rpm2img rpm2eif img2img eif2eif rpm2kit rpmbuild wrapper; do
  cat > "${BIN}/${stub}" <<EOF
#!/usr/bin/env bash
printf '%s\n' "\${0##*/}" "\$@" > "${WORK}/argv"
EOF
  chmod +x "${BIN}/${stub}"
done
export PATH="${BIN}:${PATH}"

failures=0

# Unset every variable the scripts read, so each case starts clean.
reset_env() {
  unset IMAGE_FORMAT OS_IMAGE_SIZE_GIB DATA_IMAGE_SIZE_GIB OS_IMAGE_PUBLISH_SIZE_GIB \
    DATA_IMAGE_PUBLISH_SIZE_GIB PARTITION_PLAN GUEST_IMAGES XFS_DATA_PARTITION \
    EROFS_ROOT_PARTITION UEFI_SECURE_BOOT IN_PLACE_UPDATES ENCRYPTED_STORAGE \
    EPHEMERAL_ENCRYPTION_KEYS STANDALONE_IMAGE EIF_KERNEL_FORMAT \
    ARCH PACKAGE PACKAGE_DEPENDENCIES BUILD_ID BUILD_ID_TIMESTAMP RPMBUILD_WRAPPER
  rm -f "${WORK}/argv"
}

# expect NAME EXPECTED-ARGV...: compare the recorded argv with the expectation.
expect() {
  local name="${1}"
  shift
  local expected actual
  expected="$(printf '%s\n' "$@")"
  actual="$(cat "${WORK}/argv" 2>/dev/null || echo '<no invocation>')"
  if [[ "${expected}" == "${actual}" ]]; then
    echo "ok: ${name}"
  else
    echo "FAIL: ${name}"
    diff <(echo "${expected}") <(echo "${actual}") || true
    failures=$((failures + 1))
  fi
}

image_env() {
  export OS_IMAGE_SIZE_GIB=2 DATA_IMAGE_SIZE_GIB=20 OS_IMAGE_PUBLISH_SIZE_GIB=4 \
    DATA_IMAGE_PUBLISH_SIZE_GIB=40 PARTITION_PLAN=split GUEST_IMAGES=""
}

build_image() {
  "${BIN}/build-variant-image" \
    --package-dir=/local/rpms \
    --sbom-package-dir=/local/sbom-rpms \
    --output-dir=/output \
    --external-kits-dir=/bypass/build/external-kits \
    --ovf-template=/bypass/variants/v/template.ovf
}

repack_image() {
  "${BIN}/repack-variant-image" \
    --input-dir=/bypass/build/images/x86_64-v/1.0.0-abc \
    --output-dir=/output \
    --ovf-template=/bypass/variants/v/template.ovf
}

# --- build-variant-image ------------------------------------------------------

reset_env
image_env
export IMAGE_FORMAT=raw
build_image
expect "build-variant-image raw, no features" \
  rpm2img \
  --package-dir=/local/rpms \
  --sbom-package-dir=/local/sbom-rpms \
  --output-dir=/output \
  --external-kits-path=/bypass/build/external-kits \
  --output-fmt=raw \
  --os-image-size-gib=2 \
  --data-image-size-gib=20 \
  --os-image-publish-size-gib=4 \
  --data-image-publish-size-gib=40 \
  --partition-plan=split \
  --ovf-template=/bypass/variants/v/template.ovf \
  --guest-images= \
  --with-standalone-image=no

reset_env
image_env
export IMAGE_FORMAT=uki UEFI_SECURE_BOOT=yes EROFS_ROOT_PARTITION=yes \
  XFS_DATA_PARTITION=yes IN_PLACE_UPDATES=yes ENCRYPTED_STORAGE=yes \
  EPHEMERAL_ENCRYPTION_KEYS=yes STANDALONE_IMAGE=yes GUEST_IMAGES="a b"
build_image
expect "build-variant-image uki, secure boot, every feature" \
  rpm2img \
  --package-dir=/local/rpms \
  --sbom-package-dir=/local/sbom-rpms \
  --output-dir=/output \
  --external-kits-path=/bypass/build/external-kits \
  --output-fmt=uki \
  --os-image-size-gib=2 \
  --data-image-size-gib=20 \
  --os-image-publish-size-gib=4 \
  --data-image-publish-size-gib=40 \
  --partition-plan=split \
  --ovf-template=/bypass/variants/v/template.ovf \
  "--guest-images=a b" \
  --with-xfs-data-partition=yes \
  --with-erofs-root-partition=yes \
  --with-uefi-secure-boot=yes \
  --with-in-place-updates=yes \
  --with-encrypted-storage=yes \
  --with-ephemeral-encryption-keys=yes \
  --with-uki-image=yes \
  --with-standalone-image=yes

reset_env
image_env
export IMAGE_FORMAT=eif EROFS_ROOT_PARTITION=yes EIF_KERNEL_FORMAT=bzImage
build_image
expect "build-variant-image eif" \
  rpm2eif \
  --package-dir=/local/rpms \
  --sbom-package-dir=/local/sbom-rpms \
  --output-dir=/output \
  --external-kits-path=/bypass/build/external-kits \
  --os-image-size-gib=2 \
  --with-erofs-root-partition=yes \
  --eif-kernel-format=bzImage \
  --with-standalone-image=no

# --- repack-variant-image -----------------------------------------------------

reset_env
image_env
export IMAGE_FORMAT=uki UEFI_SECURE_BOOT=yes IN_PLACE_UPDATES=yes
repack_image
expect "repack-variant-image uki, secure boot" \
  img2img \
  --input-dir=/bypass/build/images/x86_64-v/1.0.0-abc \
  --output-dir=/output \
  --output-fmt=uki \
  --os-image-size-gib=2 \
  --data-image-size-gib=20 \
  --os-image-publish-size-gib=4 \
  --data-image-publish-size-gib=40 \
  --partition-plan=split \
  --ovf-template=/bypass/variants/v/template.ovf \
  --with-uefi-secure-boot=yes \
  --with-in-place-updates=yes \
  --with-uki-image=yes \
  --with-standalone-image=no \
  --guest-images=

reset_env
image_env
export IMAGE_FORMAT=eif STANDALONE_IMAGE=yes
repack_image
expect "repack-variant-image eif" \
  eif2eif \
  --input-dir=/bypass/build/images/x86_64-v/1.0.0-abc \
  --output-dir=/output \
  --os-image-size-gib=2 \
  --with-standalone-image=yes

# --- build-kit ----------------------------------------------------------------

reset_env
export ARCH=x86_64 PACKAGE_DEPENDENCIES="pkg-a pkg-b"
"${BIN}/build-kit" --rpms-dir=/bypass/build/rpms --output-dir=/output
expect "build-kit passes the package list as one argument" \
  rpm2kit \
  --packages-dir=/bypass/build/rpms \
  --arch=x86_64 \
  "--package=pkg-a pkg-b" \
  --output-dir=/output

# --- rpmbuild-package ---------------------------------------------------------

reset_env
export ARCH=aarch64 PACKAGE=pkg-a BUILD_ID=abc1234-dirty BUILD_ID_TIMESTAMP=1700000000
"${BIN}/rpmbuild-package" --module-signing-key="${WORK}/missing.pem"
expect "rpmbuild-package without a signing key or wrapper" \
  rpmbuild -bb --clean \
  --undefine _auto_set_build_flags \
  --define "_target_cpu aarch64" \
  --define "_buildtime 1700000000" \
  --define "dist .1700000000.abc1234.br1" \
  rpmbuild/SPECS/pkg-a.spec

reset_env
export ARCH=x86_64 PACKAGE=kernel BUILD_ID=abc1234 BUILD_ID_TIMESTAMP=1700000000 \
  RPMBUILD_WRAPPER="${BIN}/wrapper"
touch "${WORK}/key.pem"
"${BIN}/rpmbuild-package" --module-signing-key="${WORK}/key.pem"
expect "rpmbuild-package with a signing key, under the wrapper" \
  wrapper \
  rpmbuild -bb --clean \
  --undefine _auto_set_build_flags \
  --define "_target_cpu x86_64" \
  --define "_buildtime 1700000000" \
  --define "dist .1700000000.abc1234.br1" \
  --define "cross_sign_kernel_modules 1" \
  --define "_cross_module_signing_key ${WORK}/key.pem" \
  rpmbuild/SPECS/kernel.spec

reset_env
export ARCH=x86_64 PACKAGE=pkg-a BUILD_ID=abc1234 BUILD_ID_TIMESTAMP=not-a-number
if "${BIN}/rpmbuild-package" --module-signing-key="${WORK}/key.pem" 2>/dev/null \
  || [[ -e "${WORK}/argv" ]]; then
  echo "FAIL: rpmbuild-package accepted a non-numeric BUILD_ID_TIMESTAMP"
  failures=$((failures + 1))
else
  echo "ok: rpmbuild-package rejects a non-numeric BUILD_ID_TIMESTAMP"
fi

if (( failures > 0 )); then
  echo "${failures} case(s) failed"
  exit 1
fi
echo "all flag-mapping cases passed"
