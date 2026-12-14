/*!
The files and environment variables that a build depends on.

buildsys prints these as `cargo:rerun-if-changed` and `cargo:rerun-if-env-changed` directives so
Cargo knows when to repeat a build. They are exposed here so other build drivers can compute the
same input sets.

Paths are returned exactly as buildsys prints them: `Cargo.toml`, the vendored module archives,
the spec, and the spec's sources and patches are relative to the package directory, and the rest
are joined onto the directories the caller passes in.
*/
mod project;
mod spec;

use crate::lookaside;
use crate::manifest::{self, ExternalFile, Manifest};
use crate::BuildType;
use buildsys_config::EXTERNAL_KIT_METADATA;
use project::ProjectInfo;
use snafu::{ResultExt, Snafu};
use spec::SpecInfo;
use std::path::{Path, PathBuf};

/// The manifest file that every build watches, relative to the package directory.
const MANIFEST_FILE: &str = "Cargo.toml";

/// The environment variable that selects the kernel module signing key.
const MODULE_SIGNING_KEY_ENV: &str = "BUILDSYS_MODULE_SIGNING_KEY";

const PACKAGE: u8 = 1 << 0;
const KIT: u8 = 1 << 1;
const VARIANT: u8 = 1 << 2;

/// Environment variables and, as bit flags, the build types that are repeated when they change.
/// Repack builds watch none of them.
const REBUILD_VARS: [(&str, u8); 15] = [
    ("BUILDSYS_ARCH", PACKAGE | KIT | VARIANT),
    ("BUILDSYS_CACERTS_BUNDLE_OVERRIDE", VARIANT),
    ("BUILDSYS_KITS_DIR", KIT),
    ("BUILDSYS_EXTERNAL_KITS_DIR", PACKAGE | KIT | VARIANT),
    ("BUILDSYS_NAME", VARIANT),
    ("BUILDSYS_IMAGES_DIR", VARIANT),
    ("BUILDSYS_OUTPUT_GENERATION_ID", PACKAGE | KIT | VARIANT),
    ("BUILDSYS_PACKAGES_DIR", PACKAGE),
    ("BUILDSYS_PRETTY_NAME", VARIANT),
    ("BUILDSYS_ROOT_DIR", PACKAGE | KIT | VARIANT),
    ("BUILDSYS_STATE_DIR", PACKAGE | KIT | VARIANT),
    ("BUILDSYS_VERSION_BUILD", KIT | VARIANT),
    ("BUILDSYS_VERSION_BUILD_TIMESTAMP", VARIANT),
    ("BUILDSYS_VERSION_IMAGE", KIT | VARIANT),
    ("TLPRIVATE_SDK_IMAGE", PACKAGE | KIT | VARIANT),
];

#[derive(Debug, Snafu)]
#[snafu(visibility(pub(crate)))]
pub enum Error {
    #[snafu(display("{source}"))]
    Spec { source: spec::error::Error },

    #[snafu(display("{source}"))]
    ProjectCrawl { source: project::error::Error },

    #[snafu(display("{source}"))]
    Manifest { source: manifest::Error },

    #[snafu(display("{source}"))]
    ExternalFileName { source: lookaside::Error },
}

pub type Result<T> = std::result::Result<T, Error>;

/// The inputs that every build type watches. They do not depend on the manifest, so buildsys
/// reports them before it parses it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommonInputs {
    /// `Cargo.toml`, relative to the package directory.
    pub manifest: PathBuf,
    /// The external kit metadata under the project root.
    pub external_kit_metadata: PathBuf,
    /// Environment variables that every build of this type depends on.
    pub env: Vec<&'static str>,
}

impl CommonInputs {
    /// The watched files, in the order buildsys reports them.
    pub fn files(&self) -> impl Iterator<Item = &Path> {
        [
            self.manifest.as_path(),
            self.external_kit_metadata.as_path(),
        ]
        .into_iter()
    }
}

/// Returns the inputs that every build of `build_type` watches.
pub fn common_inputs(root_dir: &Path, build_type: BuildType) -> CommonInputs {
    CommonInputs {
        manifest: PathBuf::from(MANIFEST_FILE),
        external_kit_metadata: root_dir.join(EXTERNAL_KIT_METADATA),
        env: env_inputs(build_type),
    }
}

/// Returns the environment variables that every build of `build_type` depends on.
pub fn env_inputs(build_type: BuildType) -> Vec<&'static str> {
    let flag = match build_type {
        BuildType::Package => PACKAGE,
        BuildType::Kit => KIT,
        BuildType::Variant => VARIANT,
        BuildType::Repack => return Vec::new(),
    };
    REBUILD_VARS
        .into_iter()
        .filter(|(_, flags)| flags & flag != 0)
        .map(|(var, _)| var)
        .collect()
}

/// Returns the archive that vendoring writes the modules of `external_file` to, relative to the
/// package directory: its `bundle-output-path`, else `bundled-<local_file_name>`.
pub fn bundle_output_path(external_file: &ExternalFile, local_file_name: &Path) -> PathBuf {
    external_file.bundle_output_path.clone().unwrap_or_else(|| {
        PathBuf::from(format!("bundled-{}", local_file_name.to_string_lossy()))
    })
}

/// The inputs of a package build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageInputs {
    pub common: CommonInputs,
    /// The module signing key variable, when the package signs kernel modules.
    pub module_signing_env: Option<&'static str>,
    /// The vendored module archives of the external files, relative to the package directory.
    pub bundle_outputs: Vec<PathBuf>,
    /// Files under the package's source groups.
    pub source_group_files: Vec<PathBuf>,
    /// The package's spec, relative to the package directory.
    pub spec: PathBuf,
    /// The spec's `Source` files, relative to the package directory.
    pub spec_sources: Vec<PathBuf>,
    /// The spec's `Patch` files, relative to the package directory.
    pub spec_patches: Vec<PathBuf>,
}

impl PackageInputs {
    /// Every environment variable the build depends on.
    pub fn env(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.common
            .env
            .iter()
            .copied()
            .chain(self.module_signing_env)
    }

    /// Every watched file, in the order buildsys reports them.
    pub fn files(&self) -> impl Iterator<Item = &Path> {
        self.common
            .files()
            .chain(self.bundle_outputs.iter().map(PathBuf::as_path))
            .chain(self.source_group_files.iter().map(PathBuf::as_path))
            .chain(std::iter::once(self.spec.as_path()))
            .chain(self.spec_sources.iter().map(PathBuf::as_path))
            .chain(self.spec_patches.iter().map(PathBuf::as_path))
    }
}

/// The package fields that determine a package build's inputs, independent of the manifest
/// format they were declared in.
#[derive(Debug, Clone, Copy)]
pub struct PackageInputSpec<'a> {
    /// The RPM package name; the spec is `<package_name>.spec` unless `spec_file` is set.
    pub package_name: &'a str,
    /// The spec, relative to the package directory, when it is not `<package_name>.spec`.
    pub spec_file: Option<&'a Path>,
    /// Whether the package signs kernel modules.
    pub module_signing: bool,
    pub external_files: &'a [ExternalFile],
    /// Source groups, relative to the sources directory.
    pub source_groups: Option<&'a [PathBuf]>,
}

/// Returns the inputs of a package build.
///
/// `package_dir` is the directory holding the package's `Cargo.toml` and spec; `sources_dir` is
/// the directory that the manifest's source groups are relative to. The spec is read, so call
/// this after fetching the package's external files, which may include it.
pub fn package_inputs(
    manifest: &Manifest,
    package_dir: &Path,
    root_dir: &Path,
    sources_dir: &Path,
) -> Result<PackageInputs> {
    let info = manifest.info();
    let spec = PackageInputSpec {
        // Package developer can override name of package if desired, e.g. to name package with
        // characters invalid in Cargo crate names
        package_name: info.package_name(),
        spec_file: None,
        module_signing: info.module_signing(),
        external_files: info.external_files().map(Vec::as_slice).unwrap_or_default(),
        source_groups: info.source_groups().map(Vec::as_slice),
    };
    package_inputs_for(
        &spec,
        common_inputs(root_dir, BuildType::Package),
        package_dir,
        sources_dir,
    )
}

/// Returns the inputs of a package build described by `spec`, with `common` as the inputs every
/// package build watches. See [`package_inputs`].
pub fn package_inputs_for(
    spec: &PackageInputSpec<'_>,
    common: CommonInputs,
    package_dir: &Path,
    sources_dir: &Path,
) -> Result<PackageInputs> {
    // Every key gets a new path, so this reruns the build whenever the key changes.
    let module_signing_env = spec.module_signing.then_some(MODULE_SIGNING_KEY_ENV);

    let mut bundle_outputs = Vec::new();
    for f in spec.external_files {
        if f.bundle_modules.as_ref().is_some_and(|m| !m.is_empty()) {
            let name = lookaside::external_file_name(f).context(ExternalFileNameSnafu)?;
            bundle_outputs.push(bundle_output_path(f, &name));
        }
    }

    let source_group_files = match spec.source_groups {
        Some(groups) => {
            let dirs = groups
                .iter()
                .map(|d| sources_dir.join(d))
                .collect::<Vec<_>>();
            ProjectInfo::crawl(&dirs).context(ProjectCrawlSnafu)?.files
        }
        None => Vec::new(),
    };

    let spec_file = spec
        .spec_file
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(format!("{}.spec", spec.package_name)));
    let spec_info = SpecInfo::new(package_dir.join(&spec_file)).context(SpecSnafu)?;

    Ok(PackageInputs {
        common,
        module_signing_env,
        bundle_outputs,
        source_group_files,
        spec: spec_file,
        spec_sources: spec_info.sources,
        spec_patches: spec_info.patches,
    })
}

/// Returns the inputs of a kit build.
pub fn kit_inputs(root_dir: &Path) -> CommonInputs {
    common_inputs(root_dir, BuildType::Kit)
}

/// The inputs of a variant build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VariantInputs {
    pub common: CommonInputs,
    /// The guest variants this variant embeds, with their install paths.
    pub guest_images: Vec<(String, PathBuf)>,
    /// The image directory of each guest variant, so rebuilding a guest rebuilds this variant.
    pub guest_image_dirs: Vec<PathBuf>,
}

impl VariantInputs {
    /// Every watched file or directory, in the order buildsys reports them.
    pub fn files(&self) -> impl Iterator<Item = &Path> {
        self.common
            .files()
            .chain(self.guest_image_dirs.iter().map(PathBuf::as_path))
    }
}

/// Returns the inputs of a variant build.
pub fn variant_inputs(
    manifest: &Manifest,
    root_dir: &Path,
    arch: &str,
    version_full: &str,
    image_dir: &Path,
) -> Result<VariantInputs> {
    let guest_images = manifest.guest_image_variant_deps().context(ManifestSnafu)?;
    let guests = guest_images.iter().map(|(guest, _)| guest.as_str());
    let guest_image_dirs = guest_image_dirs(guests, arch, version_full, image_dir);
    Ok(VariantInputs {
        common: common_inputs(root_dir, BuildType::Variant),
        guest_images,
        guest_image_dirs,
    })
}

/// Returns the image directory of each guest variant: `<image_dir>/<arch>-<guest>/<version_full>`.
pub fn guest_image_dirs<'a>(
    guests: impl IntoIterator<Item = &'a str>,
    arch: &str,
    version_full: &str,
    image_dir: &Path,
) -> Vec<PathBuf> {
    guests
        .into_iter()
        .map(|guest| crate::layout::variant_image_dir(image_dir, arch, guest, version_full))
        .collect()
}

#[cfg(test)]
mod test {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn write(path: &Path, content: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    /// Builds a one-package workspace and returns its root, the package dir, and the manifest.
    fn fixture(build_package: &str) -> (TempDir, PathBuf, Manifest) {
        let root = TempDir::new().unwrap();
        write(
            &root.path().join("Cargo.toml"),
            "[workspace]\nresolver = \"2\"\nmembers = [\"packages/pkg-a\"]\n",
        );
        let package_dir = root.path().join("packages/pkg-a");
        write(
            &package_dir.join("Cargo.toml"),
            &format!(
                "[package]\nname = \"pkg-a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
                 publish = false\nbuild = \"../build.rs\"\n\n[lib]\npath = \"../packages.rs\"\n\n\
                 [package.metadata.build-package]\n{build_package}"
            ),
        );
        write(&root.path().join("packages/build.rs"), "fn main() {}\n");
        write(&root.path().join("packages/packages.rs"), "");
        write(
            &package_dir.join("pkg-a.spec"),
            "Name: pkg-a\nSource0: pkg-a-1.0.tar.gz\nSource1: %{name}.conf\n\
             Source2: ../outside.txt\nPatch0001: 0001-fix.patch\n",
        );
        write(&root.path().join("sources/hello/src/main.rs"), "");
        write(&root.path().join("sources/hello/.hidden"), "");
        write(&root.path().join("sources/hello/target/junk"), "");
        write(&root.path().join("sources/hello/README.md"), "");

        let metadata = root.path().join("cargo-metadata.json");
        let output = std::process::Command::new(env!("CARGO"))
            .args([
                "metadata",
                "--format-version",
                "1",
                "--offline",
                "--manifest-path",
            ])
            .arg(root.path().join("Cargo.toml"))
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        fs::write(&metadata, output.stdout).unwrap();

        let manifest = Manifest::new(package_dir.join("Cargo.toml"), &metadata).unwrap();
        (root, package_dir, manifest)
    }

    #[test]
    fn package_inputs_in_emission_order() {
        let (root, package_dir, manifest) = fixture(
            "source-groups = [\"hello\"]\nmodule-signing = true\n\n\
             [[package.metadata.build-package.external-files]]\n\
             url = \"https://example.com/go-mod-1.0.tar.gz\"\nsha512 = \"abc\"\n\
             bundle-modules = [\"go\"]\n\n\
             [[package.metadata.build-package.external-files]]\n\
             url = \"https://example.com/crate-1.0.tar.gz\"\nsha512 = \"def\"\n\
             bundle-modules = [\"rust\"]\nbundle-output-path = \"vendored-crate.tar.gz\"\n\n\
             [[package.metadata.build-package.external-files]]\n\
             url = \"https://example.com/plain-1.0.tar.gz\"\nsha512 = \"123\"\n",
        );
        let sources_dir = root.path().join("sources");
        let inputs = package_inputs(&manifest, &package_dir, root.path(), &sources_dir).unwrap();

        let env = inputs.env().collect::<Vec<_>>();
        assert_eq!(env.first(), Some(&"BUILDSYS_ARCH"));
        assert_eq!(env.last(), Some(&"BUILDSYS_MODULE_SIGNING_KEY"));
        assert!(env.contains(&"TLPRIVATE_SDK_IMAGE"));
        assert!(!env.contains(&"BUILDSYS_IMAGES_DIR"));
        assert_eq!(
            inputs.files().map(Path::to_path_buf).collect::<Vec<_>>(),
            vec![
                PathBuf::from("Cargo.toml"),
                root.path().join(EXTERNAL_KIT_METADATA),
                PathBuf::from("bundled-go-mod-1.0.tar.gz"),
                PathBuf::from("vendored-crate.tar.gz"),
                sources_dir.join("hello/src/main.rs"),
                PathBuf::from("pkg-a.spec"),
                PathBuf::from("pkg-a-1.0.tar.gz"),
                PathBuf::from("0001-fix.patch"),
            ]
        );
    }

    #[test]
    fn package_inputs_without_options() {
        let (root, package_dir, manifest) = fixture("");
        let inputs = package_inputs(
            &manifest,
            &package_dir,
            root.path(),
            &root.path().join("sources"),
        )
        .unwrap();
        assert_eq!(inputs.env().collect::<Vec<_>>(), env_inputs(BuildType::Package));
        assert!(inputs.bundle_outputs.is_empty());
        assert!(inputs.source_group_files.is_empty());
        assert_eq!(inputs.spec, PathBuf::from("pkg-a.spec"));
    }

    #[test]
    fn env_inputs_per_build_type() {
        let variant = env_inputs(BuildType::Variant);
        assert!(variant.contains(&"BUILDSYS_ARCH"));
        assert!(variant.contains(&"BUILDSYS_IMAGES_DIR"));
        assert!(!variant.contains(&"BUILDSYS_PACKAGES_DIR"));

        let package = env_inputs(BuildType::Package);
        assert!(package.contains(&"BUILDSYS_ARCH"));
        assert!(package.contains(&"BUILDSYS_PACKAGES_DIR"));
        assert!(!package.contains(&"BUILDSYS_KITS_DIR"));

        let kit = env_inputs(BuildType::Kit);
        assert!(kit.contains(&"BUILDSYS_ARCH"));
        assert!(kit.contains(&"BUILDSYS_KITS_DIR"));
        assert!(!kit.contains(&"BUILDSYS_IMAGES_DIR"));

        assert!(env_inputs(BuildType::Repack).is_empty());
    }

    #[test]
    fn guest_image_dirs_layout() {
        assert_eq!(
            guest_image_dirs(
                ["guest-a", "guest-b"],
                "x86_64",
                "1.2.3-abc",
                Path::new("/img")
            ),
            vec![
                PathBuf::from("/img/x86_64-guest-a/1.2.3-abc"),
                PathBuf::from("/img/x86_64-guest-b/1.2.3-abc"),
            ]
        );
    }
}
