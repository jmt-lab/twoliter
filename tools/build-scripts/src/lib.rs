//! The single source of truth for the scripts and assets that build Bottlerocket artifacts.
//!
//! Every file under `scripts/`, `assets/`, and `legacy/` is embedded here as a [`Script`]. The
//! `name` of each entry is its path with the top-level directory dropped, which is also its path
//! inside twoliter's embedded tools tarball (so `assets/waves/ohno.toml` is `waves/ohno.toml`).

include!(concat!(env!("OUT_DIR"), "/fingerprint.rs"));

/// One embedded script or asset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Script {
    /// Path relative to the staging directory, e.g. `rpm2img` or `waves/ohno.toml`.
    pub name: &'static str,
    /// File contents.
    pub body: &'static str,
    /// Unix permission bits.
    pub mode: u32,
}

macro_rules! script {
    ($const:ident, $dir:literal, $name:literal, $mode:literal) => {
        #[doc = concat!("`", $dir, "/", $name, "`")]
        pub const $const: Script = Script {
            name: $name,
            body: include_str!(concat!("../", $dir, "/", $name)),
            mode: $mode,
        };
    };
}

script!(BUILDER_GROUP_SPEC, "assets", "builder-group.spec", 0o644);
script!(METADATA_SPEC, "assets", "metadata.spec", 0o644);
script!(
    WAVES_ACCELERATED,
    "assets",
    "waves/accelerated-waves.toml",
    0o644
);
script!(WAVES_DEFAULT, "assets", "waves/default-waves.toml", 0o644);
script!(WAVES_OHNO, "assets", "waves/ohno.toml", 0o644);
script!(WAVES_SLOW_ROLL, "assets", "waves/slow-roll.toml", 0o644);
script!(BUILD_DOCKERFILE, "legacy", "build.Dockerfile", 0o644);
script!(
    BUILD_DOCKERFILE_DOCKERIGNORE,
    "legacy",
    "build.Dockerfile.dockerignore",
    0o644
);
script!(MAKEFILE_TOML, "legacy", "Makefile.toml", 0o644);
script!(BOOT_CONFIG, "scripts", "boot-config", 0o755);
script!(CHECK_LICENSES, "scripts", "check-licenses", 0o755);
script!(DOCKER_CARGO, "scripts", "docker-cargo", 0o755);
script!(DOCKER_GO, "scripts", "docker-go", 0o755);
script!(EIF2EIF, "scripts", "eif2eif", 0o755);
script!(EIF_SIGN_HELPER, "scripts", "eif-sign-helper", 0o755);
script!(GUEST_IMAGES_HELPER, "scripts", "guest-images-helper", 0o644);
script!(IMG2IMG, "scripts", "img2img", 0o755);
script!(IMGHELPER, "scripts", "imghelper", 0o755);
script!(OCIHELPER, "scripts", "ocihelper", 0o644);
script!(PARTYPLANNER, "scripts", "partyplanner", 0o755);
script!(RPM2EIF, "scripts", "rpm2eif", 0o755);
script!(RPM2IMG, "scripts", "rpm2img", 0o755);
script!(RPM2KIT, "scripts", "rpm2kit", 0o755);
script!(RPM2KMODKIT, "scripts", "rpm2kmodkit", 0o755);
script!(RPM2MIGRATIONS, "scripts", "rpm2migrations", 0o755);
script!(BUILD_KIT, "scripts", "build-kit", 0o755);
script!(BUILD_KMODKIT, "scripts", "build-kmodkit", 0o755);
script!(BUILD_METADATA_RPM, "scripts", "build-metadata-rpm", 0o755);
script!(BUILD_MIGRATIONS, "scripts", "build-migrations", 0o755);
script!(BUILD_VARIANT_IMAGE, "scripts", "build-variant-image", 0o755);
script!(BUILDER_GROUP_RPM, "scripts", "builder-group-rpm", 0o755);
script!(FETCH_VARIANT_RPMS, "scripts", "fetch-variant-rpms", 0o755);
script!(
    REPACK_VARIANT_IMAGE,
    "scripts",
    "repack-variant-image",
    0o755
);
script!(RPM_LOCAL_REPO, "scripts", "rpm-local-repo", 0o644);
script!(
    RPM_MACROS_AND_BCONDS,
    "scripts",
    "rpm-macros-and-bconds",
    0o755
);
script!(RPMBUILD_BUILDDEP, "scripts", "rpmbuild-builddep", 0o755);
script!(RPMBUILD_COLLECT, "scripts", "rpmbuild-collect", 0o755);
script!(RPMBUILD_PACKAGE, "scripts", "rpmbuild-package", 0o755);
script!(RPMBUILD_PREPARE, "scripts", "rpmbuild-prepare", 0o755);
script!(
    VENDOR_CARGO_MODULES,
    "scripts",
    "vendor-cargo-modules",
    0o755
);
script!(VENDOR_GO_MODULES, "scripts", "vendor-go-modules", 0o755);
script!(VENDOR_GO_SOURCES, "scripts", "vendor-go-sources", 0o755);

static ALL: &[Script] = &[
    BUILDER_GROUP_SPEC,
    METADATA_SPEC,
    WAVES_ACCELERATED,
    WAVES_DEFAULT,
    WAVES_OHNO,
    WAVES_SLOW_ROLL,
    BUILD_DOCKERFILE,
    BUILD_DOCKERFILE_DOCKERIGNORE,
    MAKEFILE_TOML,
    BOOT_CONFIG,
    CHECK_LICENSES,
    DOCKER_CARGO,
    DOCKER_GO,
    EIF2EIF,
    EIF_SIGN_HELPER,
    GUEST_IMAGES_HELPER,
    IMG2IMG,
    IMGHELPER,
    OCIHELPER,
    PARTYPLANNER,
    RPM2EIF,
    RPM2IMG,
    RPM2KIT,
    RPM2KMODKIT,
    RPM2MIGRATIONS,
    BUILD_KIT,
    BUILD_KMODKIT,
    BUILD_METADATA_RPM,
    BUILD_MIGRATIONS,
    BUILD_VARIANT_IMAGE,
    BUILDER_GROUP_RPM,
    FETCH_VARIANT_RPMS,
    REPACK_VARIANT_IMAGE,
    RPM_LOCAL_REPO,
    RPM_MACROS_AND_BCONDS,
    RPMBUILD_BUILDDEP,
    RPMBUILD_COLLECT,
    RPMBUILD_PACKAGE,
    RPMBUILD_PREPARE,
    VENDOR_CARGO_MODULES,
    VENDOR_GO_MODULES,
    VENDOR_GO_SOURCES,
];

/// Every embedded script and asset, for bulk staging and fingerprinting.
pub fn all() -> &'static [Script] {
    ALL
}

impl Script {
    /// The lowercase hex sha256 of [`Script::body`], computed at build time.
    pub fn sha256(&self) -> &'static str {
        SHA256
            .iter()
            .find(|(name, _)| *name == self.name)
            .map(|(_, sha)| *sha)
            .expect("every embedded script has a digest")
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use std::collections::BTreeMap;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    fn walk(dir: &Path, prefix: &str, out: &mut BTreeMap<String, (u32, String)>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name().into_string().unwrap();
            let rel = if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            };
            let path = entry.path();
            if entry.file_type().unwrap().is_dir() {
                if rel != "tests" || !dir.ends_with("scripts") {
                    walk(&path, &rel, out);
                }
            } else {
                // Normalize as git does, so a checkout under a umask such as 0002 still matches.
                let mode = if entry.metadata().unwrap().permissions().mode() & 0o111 != 0 {
                    0o755
                } else {
                    0o644
                };
                let body = std::fs::read_to_string(&path).unwrap();
                assert!(
                    out.insert(rel.clone(), (mode, body)).is_none(),
                    "duplicate {rel}"
                );
            }
        }
    }

    /// Fails when a file is added to or removed from disk without updating this crate.
    #[test]
    fn all_matches_disk() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut on_disk = BTreeMap::new();
        for dir in ["scripts", "assets", "legacy"] {
            walk(&root.join(dir), "", &mut on_disk);
        }
        let embedded: BTreeMap<String, (u32, String)> = all()
            .iter()
            .map(|s| (s.name.to_string(), (s.mode, s.body.to_string())))
            .collect();
        assert_eq!(all().len(), embedded.len(), "duplicate names in all()");
        assert_eq!(
            on_disk.keys().collect::<Vec<_>>(),
            embedded.keys().collect::<Vec<_>>()
        );
        for (name, (mode, body)) in &on_disk {
            let (emb_mode, emb_body) = &embedded[name];
            assert_eq!(mode, emb_mode, "mode mismatch for {name}");
            assert!(body == emb_body, "content mismatch for {name}");
        }
    }

    #[test]
    fn every_script_has_a_digest() {
        for script in all() {
            let sha = script.sha256();
            assert_eq!(sha.len(), 64, "{}", script.name);
        }
        assert_ne!(RPM2IMG.sha256(), IMGHELPER.sha256());
    }

    #[test]
    fn fingerprint_is_sha256_hex() {
        assert_eq!(FINGERPRINT.len(), 64);
        assert!(FINGERPRINT.bytes().all(|b| b.is_ascii_hexdigit()));
    }
}
