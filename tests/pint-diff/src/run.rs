//! The differential flow: build one checkout with twoliter and with
//! `pint build --legacy-layout`, each in its own copy, then compare the two `build/` trees.

use crate::{diff, Report};
use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::str::FromStr;

/// What to build: `package:<name>`, `kit:<name>`, `variant:<name>`, or `repack:<variant>` (a
/// variant build, then a repack of it).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub kind: Kind,
    pub name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Package,
    Kit,
    Variant,
    Repack,
}

impl Kind {
    fn as_str(self) -> &'static str {
        match self {
            Kind::Package => "package",
            Kind::Kit => "kit",
            Kind::Variant => "variant",
            Kind::Repack => "repack",
        }
    }
}

impl FromStr for Target {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        let (kind, name) = s
            .split_once(':')
            .ok_or_else(|| format!("expected <kind>:<name>, not '{s}'"))?;
        let kind = match kind {
            "package" => Kind::Package,
            "kit" => Kind::Kit,
            "variant" => Kind::Variant,
            "repack" => Kind::Repack,
            other => {
                return Err(format!(
                    "unknown kind '{other}'; expected package, kit, variant, or repack"
                ))
            }
        };
        Ok(Self {
            kind,
            name: name.to_string(),
        })
    }
}

/// The tools and options of a run.
#[derive(Debug, Clone)]
pub struct Tools {
    pub twoliter: PathBuf,
    pub pint: PathBuf,
    pub arch: String,
    /// Extra environment for both tools, e.g. `SSL_CERT_FILE` for a test registry.
    pub env: Vec<(String, String)>,
    /// A Secure Boot signing profile, copied into both checkouts as `sbkeys/<name>` and
    /// selected for both tools, so they sign with the same keys.
    pub sbkeys_profile: Option<PathBuf>,
}

/// The variable both tools read the sbkeys profile name from.
const SBKEYS_PROFILE_ENV: &str = "BUILDSYS_SBKEYS_PROFILE";

/// Copies the profile `dir` into each checkout in `roots`, in place of any profile of that name
/// the checkout has, and returns its name.
fn install_sbkeys(dir: &Path, roots: &[&Path]) -> Result<String> {
    let name = dir
        .file_name()
        .with_context(|| format!("{} has no name", dir.display()))?
        .to_string_lossy()
        .into_owned();
    for root in roots {
        let sbkeys = root.join("sbkeys");
        std::fs::create_dir_all(&sbkeys)?;
        // `cp -a` would copy the profile into an existing one, as `sbkeys/<name>/<name>`.
        match std::fs::remove_dir_all(sbkeys.join(&name)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(e).with_context(|| format!("replacing sbkeys/{name}"));
            }
            _ => {}
        }
        let out = Command::new("cp")
            .arg("-a")
            .arg(dir)
            .arg(sbkeys.join(&name))
            .output()?;
        if !out.status.success() {
            bail!(
                "copying {}: {}",
                dir.display(),
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }
    Ok(name)
}

/// Every kit directory under `repo/kits`, as a target: what `make pint-diff` builds by default.
pub fn default_targets(repo: &Path) -> Result<Vec<Target>> {
    let mut targets = Vec::new();
    for dir in crate::entries(&repo.join("kits"))? {
        if dir.join("Cargo.toml").is_file() {
            targets.push(Target {
                kind: Kind::Kit,
                name: dir.file_name().unwrap().to_string_lossy().into_owned(),
            });
        }
    }
    if targets.is_empty() {
        bail!("{} has no kits; name the targets to build", repo.display());
    }
    Ok(targets)
}

/// The names of package `name` (either one) under `repo/packages`: the Cargo name, which
/// twoliter's `build-package` passes to `cargo build --package`, and the buildsys name
/// (`package-name`, else the Cargo name), which pint keys packages by.
fn package_names(repo: &Path, name: &str) -> Result<(String, String)> {
    for dir in crate::entries(&repo.join("packages"))? {
        let manifest = dir.join("Cargo.toml");
        if !manifest.is_file() {
            continue;
        }
        let body = std::fs::read_to_string(&manifest)
            .with_context(|| format!("reading {}", manifest.display()))?;
        let table: toml::Table =
            toml::from_str(&body).with_context(|| format!("parsing {}", manifest.display()))?;
        let package = table.get("package");
        let Some(cargo) = package.and_then(|p| p.get("name")).and_then(|n| n.as_str()) else {
            continue;
        };
        let buildsys = package
            .and_then(|p| p.get("metadata"))
            .and_then(|m| m.get("build-package"))
            .and_then(|b| b.get("package-name"))
            .and_then(|n| n.as_str())
            .unwrap_or(cargo);
        if name == cargo || name == buildsys {
            return Ok((cargo.to_string(), buildsys.to_string()));
        }
    }
    bail!("{} has no package {name}", repo.join("packages").display())
}

/// Copies `from` to `to`, leaving out build outputs (`build/`, `target/`) at the top level.
/// An earlier copy at `to` is removed first, so a rerun starts from the checkout as it is.
fn copy_checkout(from: &Path, to: &Path) -> Result<()> {
    match std::fs::remove_dir_all(to) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            return Err(e).with_context(|| format!("removing {}", to.display()));
        }
        _ => {}
    }
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let name = entry.file_name();
        if name == "build" || name == "target" {
            continue;
        }
        let out = Command::new("cp")
            .arg("-a")
            .arg(entry.path())
            .arg(to.join(&name))
            .output()?;
        if !out.status.success() {
            bail!(
                "copying {}: {}",
                entry.path().display(),
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }
    Ok(())
}

fn run(tools: &Tools, cmd: &mut Command) -> Result<()> {
    cmd.envs(tools.env.iter().map(|(k, v)| (k, v)));
    let status = cmd.status().with_context(|| format!("running {cmd:?}"))?;
    if !status.success() {
        bail!("{cmd:?} failed with {status}");
    }
    Ok(())
}

/// Builds `targets` of the checkout `repo` with twoliter and with pint, in copies under `work`,
/// and compares the outputs. pint uses the `Twoliter.lock` that `twoliter update` wrote, which
/// `pint update` reproduces byte for byte.
pub fn build_and_diff(
    repo: &Path,
    work: &Path,
    tools: &Tools,
    targets: &[Target],
) -> Result<Report> {
    // (twoliter's name, pint's name) of each target.
    let names = targets
        .iter()
        .map(|t| match t.kind {
            Kind::Package => package_names(repo, &t.name),
            Kind::Kit | Kind::Variant | Kind::Repack => Ok((t.name.clone(), t.name.clone())),
        })
        .collect::<Result<Vec<_>>>()?;
    let (by_twoliter, by_pint) = (work.join("twoliter"), work.join("pint"));
    copy_checkout(repo, &by_twoliter)?;
    copy_checkout(repo, &by_pint)?;
    let mut tools = tools.clone();
    if let Some(dir) = &tools.sbkeys_profile {
        let name = install_sbkeys(dir, &[&by_twoliter, &by_pint])?;
        tools.env.push((SBKEYS_PROFILE_ENV.to_string(), name));
    }
    let tools = &tools;

    let project = by_twoliter.join("Twoliter.toml");
    let twoliter = |args: &[&str]| {
        let mut cmd = Command::new(&tools.twoliter);
        cmd.args(args);
        cmd
    };
    let project_arg = project.to_str().context("non-UTF-8 project path")?;
    let arch = tools.arch.as_str();
    run(
        tools,
        &mut twoliter(&["update", "--project-path", project_arg]),
    )?;
    run(
        tools,
        &mut twoliter(&["fetch", "--project-path", project_arg, "--arch", arch]),
    )?;
    let cargo_home = by_twoliter.join(".cargo");
    for (target, (name, _)) in targets.iter().zip(&names) {
        let mut cmd = match target.kind {
            Kind::Kit | Kind::Variant => twoliter(&[
                "build",
                target.kind.as_str(),
                name,
                "--project-path",
                project_arg,
                "--arch",
                arch,
            ]),
            Kind::Repack => {
                run(
                    tools,
                    &mut twoliter(&[
                        "build",
                        "variant",
                        name,
                        "--project-path",
                        project_arg,
                        "--arch",
                        arch,
                    ]),
                )?;
                let mut cmd = twoliter(&[
                    "make",
                    "--project-path",
                    project_arg,
                    "--cargo-home",
                    cargo_home.to_str().context("non-UTF-8 path")?,
                    "--arch",
                    arch,
                    "repack-variant",
                ]);
                cmd.env("BUILDSYS_VARIANT", name);
                cmd
            }
            Kind::Package => {
                let mut cmd = twoliter(&[
                    "make",
                    "--project-path",
                    project_arg,
                    "--cargo-home",
                    cargo_home.to_str().context("non-UTF-8 path")?,
                    "--arch",
                    arch,
                    "build-package",
                ]);
                cmd.env("PACKAGE", name);
                cmd
            }
        };
        run(tools, &mut cmd)?;
    }

    std::fs::copy(
        by_twoliter.join("Twoliter.lock"),
        by_pint.join("Twoliter.lock"),
    )
    .context("copying Twoliter.lock")?;
    for (target, (_, name)) in targets.iter().zip(&names) {
        if target.kind == Kind::Repack {
            run(
                tools,
                Command::new(&tools.pint)
                    .arg("--project")
                    .arg(&by_pint)
                    .args(["--arch", arch, "build", "--legacy-layout"])
                    .args(["variant", name.as_str()]),
            )?;
        }
        run(
            tools,
            Command::new(&tools.pint)
                .arg("--project")
                .arg(&by_pint)
                .args(["--arch", arch, "build", "--legacy-layout"])
                .args([target.kind.as_str(), name.as_str()]),
        )?;
    }

    diff(&by_twoliter, &by_pint, arch)
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn targets_parse() {
        assert_eq!(
            "kit:core-kit".parse::<Target>().unwrap(),
            Target {
                kind: Kind::Kit,
                name: "core-kit".into()
            }
        );
        assert!("image:x".parse::<Target>().is_err());
        assert_eq!(
            "repack:aws-dev".parse::<Target>().unwrap().kind,
            Kind::Repack
        );
        assert!("core-kit".parse::<Target>().is_err());
    }

    #[test]
    fn package_targets_resolve_to_both_names() {
        let repo = local_kit();
        let expected = ("pkg-a-1_27".to_string(), "pkg-a-1.27".to_string());
        assert_eq!(package_names(&repo, "pkg-a-1.27").unwrap(), expected);
        assert_eq!(package_names(&repo, "pkg-a-1_27").unwrap(), expected);
        assert!(package_names(&repo, "nope").is_err());
    }

    /// A checkout that has a profile of the same name gets the requested one in its place.
    #[test]
    fn sbkeys_profiles_replace_the_checkouts() {
        let (src, checkout) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let profile = src.path().join("local");
        std::fs::create_dir_all(&profile).unwrap();
        std::fs::write(profile.join("db.crt"), "requested").unwrap();
        let existing = checkout.path().join("sbkeys/local");
        std::fs::create_dir_all(&existing).unwrap();
        std::fs::write(existing.join("db.crt"), "old").unwrap();
        std::fs::write(existing.join("stale.key"), "old").unwrap();
        assert_eq!(
            install_sbkeys(&profile, &[checkout.path()]).unwrap(),
            "local"
        );
        assert_eq!(
            std::fs::read_to_string(existing.join("db.crt")).unwrap(),
            "requested"
        );
        assert!(!existing.join("local").exists() && !existing.join("stale.key").exists());
    }

    fn local_kit() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../projects/local-kit")
    }

    #[test]
    fn checkouts_are_copied_without_outputs() {
        let (from, to) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        for dir in ["build/rpms", "target/debug", "kits/core-kit"] {
            std::fs::create_dir_all(from.path().join(dir)).unwrap();
        }
        std::fs::write(from.path().join("kits/core-kit/Cargo.toml"), "").unwrap();
        copy_checkout(from.path(), &to.path().join("copy")).unwrap();
        let copy = to.path().join("copy");
        assert!(copy.join("kits/core-kit/Cargo.toml").is_file());
        assert!(!copy.join("build").exists() && !copy.join("target").exists());
        // A second copy replaces the first instead of nesting into it.
        std::fs::create_dir_all(copy.join("build/rpms")).unwrap();
        copy_checkout(from.path(), &copy).unwrap();
        assert!(!copy.join("kits/kits").exists() && !copy.join("build").exists());
        assert_eq!(
            default_targets(&copy).unwrap(),
            vec![Target {
                kind: Kind::Kit,
                name: "core-kit".into()
            }]
        );
    }
}
