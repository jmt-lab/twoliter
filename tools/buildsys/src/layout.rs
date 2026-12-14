//! Where buildsys writes what it builds, under the directories twoliter's `Makefile.toml` passes
//! it (`BUILDSYS_PACKAGES_DIR`, `BUILDSYS_KITS_DIR`, `BUILDSYS_IMAGES_DIR`).

use std::path::{Path, PathBuf};

/// The RPMs of `package` (its buildsys package name): `<packages_dir>/<package>/`.
pub fn package_dir(packages_dir: &Path, package: &str) -> PathBuf {
    packages_dir.join(package)
}

/// The output of `kit`: `<kits_dir>/<kit>/`, which holds a repository per architecture.
pub fn kit_dir(kits_dir: &Path, kit: &str) -> PathBuf {
    kits_dir.join(kit)
}

/// The images of `variant` for `arch`: `<images_dir>/<arch>-<variant>/<version_full>/`, where
/// `version_full` is `<release-version>-<build id>`.
pub fn variant_image_dir(
    images_dir: &Path,
    arch: &str,
    variant: &str,
    version_full: &str,
) -> PathBuf {
    images_dir
        .join(format!("{arch}-{variant}"))
        .join(version_full)
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn layout() {
        let build = Path::new("/p/build");
        assert_eq!(
            package_dir(&build.join("rpms"), "kernel-6.1"),
            Path::new("/p/build/rpms/kernel-6.1")
        );
        assert_eq!(
            kit_dir(&build.join("kits"), "core-kit"),
            Path::new("/p/build/kits/core-kit")
        );
        assert_eq!(
            variant_image_dir(&build.join("images"), "x86_64", "aws-dev", "1.0.0-abcd1234"),
            Path::new("/p/build/images/x86_64-aws-dev/1.0.0-abcd1234")
        );
    }
}
