//! `Twoliter.override.toml`, `--override <path>`, and `--vendor <name>=<registry>`.
//!
//! The sources are merged in that order, later ones winning: vendors per name, kit pins per
//! `(vendor, name)`, image redirects per `(vendor, image)`, and the SDK pin as a whole. `ProjectModel::validate` checks the result
//! against the project, and lowering applies it.

use crate::model::{Overrides, Vendor};
use snafu::{ResultExt, Snafu, ensure};
use std::path::{Path, PathBuf};

/// The override file discovered next to `Twoliter.toml`.
pub const OVERRIDE_FILE: &str = "Twoliter.override.toml";

#[derive(Debug, Snafu)]
#[snafu(visibility(pub(crate)))]
pub enum Error {
    #[snafu(display("override file not found: {}", path.display()))]
    NotFound { path: PathBuf },

    #[snafu(display("failed to read {}: {source}", path.display()))]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },

    #[snafu(display("failed to parse {}: {source}", path.display()))]
    Parse {
        path: PathBuf,
        source: toml::de::Error,
    },
}

/// Folds `other` into `base`; `other` wins.
pub fn merge(base: &mut Overrides, other: Overrides) {
    base.vendor.extend(other.vendor);
    for pin in other.kit_override {
        match base
            .kit_override
            .iter_mut()
            .find(|existing| existing.vendor == pin.vendor && existing.name == pin.name)
        {
            Some(existing) => *existing = pin,
            None => base.kit_override.push(pin),
        }
    }
    if other.sdk_override.is_some() {
        base.sdk_override = other.sdk_override;
    }
    for (vendor, images) in other.image {
        base.image.entry(vendor).or_default().extend(images);
    }
}

/// The overrides from `--vendor <name>=<registry>` pairs. Later pairs win.
pub fn from_cli(pairs: &[(String, String)]) -> Overrides {
    Overrides {
        vendor: pairs
            .iter()
            .map(|(name, registry)| {
                (
                    name.clone(),
                    Vendor {
                        registry: registry.clone(),
                    },
                )
            })
            .collect(),
        ..Default::default()
    }
}

/// Reads an override file, resolving `local-path` pins against the file's directory.
fn read(path: &Path) -> Result<Overrides, Error> {
    let body = std::fs::read_to_string(path).context(ReadSnafu { path })?;
    let mut overrides: Overrides = toml::from_str(&body).context(ParseSnafu { path })?;
    let file = std::path::absolute(path).context(ReadSnafu { path })?;
    let dir = file.parent().unwrap_or(Path::new("/"));
    let pins = overrides
        .kit_override
        .iter_mut()
        .chain(overrides.sdk_override.as_mut());
    for pin in pins {
        if let Some(local) = &mut pin.local_path {
            *local = dir.join(&*local);
        }
    }
    Ok(overrides)
}

/// Merges the auto-discovered override file in `root`, each of `files`, and `vendors`.
pub fn collect(
    root: &Path,
    files: &[PathBuf],
    vendors: &[(String, String)],
) -> Result<Overrides, Error> {
    let mut merged = Overrides::default();
    let auto = root.join(OVERRIDE_FILE);
    if auto.is_file() {
        merge(&mut merged, read(&auto)?);
    }
    for path in files {
        ensure!(path.is_file(), NotFoundSnafu { path });
        merge(&mut merged, read(path)?);
    }
    merge(&mut merged, from_cli(vendors));
    Ok(merged)
}

#[cfg(test)]
mod test {
    use super::*;

    fn parse(body: &str) -> Overrides {
        toml::from_str(body).unwrap()
    }

    #[test]
    fn later_sources_win() {
        let mut base = parse(
            r#"
            [vendor.bottlerocket]
            registry = "a"

            [[kit-override]]
            name = "core-kit"
            vendor = "bottlerocket"
            version = "1.0.0"
            digest = "sha256:aa"

            [sdk-override]
            name = "bottlerocket-sdk"
            vendor = "bottlerocket"
            version = "0.1.0"
            local-path = "sdk.tar"
            "#,
        );
        merge(
            &mut base,
            parse(
                r#"
                [[kit-override]]
                name = "core-kit"
                vendor = "bottlerocket"
                version = "2.0.0"
                local-path = "kit.tar"
                "#,
            ),
        );
        merge(&mut base, from_cli(&[("bottlerocket".into(), "b".into())]));
        assert_eq!(base.vendor["bottlerocket"].registry, "b");
        assert_eq!(base.kit_override.len(), 1);
        assert_eq!(base.kit_override[0].version.to_string(), "2.0.0");
        assert!(base.sdk_override.is_some());
    }

    #[test]
    fn image_redirects_merge_per_image() {
        let mut base = parse(
            r#"
            [image.bottlerocket.bottlerocket-sdk]
            registry = "a"
            [image.bottlerocket.core-kit]
            name = "core-kit-mirror"
            "#,
        );
        merge(
            &mut base,
            parse("[image.bottlerocket.bottlerocket-sdk]\nregistry = \"b\"\n"),
        );
        let images = &base.image["bottlerocket"];
        assert_eq!(images["bottlerocket-sdk"].registry.as_deref(), Some("b"));
        assert_eq!(images["core-kit"].name.as_deref(), Some("core-kit-mirror"));
        assert!(toml::from_str::<Overrides>("[image.v.i]\nbogus = 1\n").is_err());
    }

    #[test]
    fn rejects_unknown_fields() {
        assert!(toml::from_str::<Overrides>("[vendor.x]\nregistry = \"r\"\nextra = 1\n").is_err());
        assert!(toml::from_str::<Overrides>("bogus = 1\n").is_err());
    }

    #[test]
    fn local_paths_are_relative_to_the_override_file() {
        let root = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let file = other.path().join("pins.toml");
        std::fs::write(
            &file,
            r#"
            [sdk-override]
            name = "bottlerocket-sdk"
            vendor = "bottlerocket"
            version = "0.1.0"
            local-path = "sdk.tar"
            "#,
        )
        .unwrap();
        let merged = collect(root.path(), &[file], &[]).unwrap();
        assert_eq!(
            merged.sdk_override.unwrap().local_path.unwrap(),
            other.path().join("sdk.tar")
        );
    }

    #[test]
    fn missing_file_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let err = collect(dir.path(), &[dir.path().join("nope.toml")], &[]).unwrap_err();
        assert!(matches!(err, Error::NotFound { .. }));
    }
}
