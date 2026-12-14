//! Variables of twoliter's `Makefile.toml`, read from the embedded copy in `build-scripts`, so
//! pint does not restate the legacy defaults and paths.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::LazyLock;

/// The plain-string variables of the `[env]` table. Script and conditional variables are left
/// out: they have no static value.
static ENV: LazyLock<BTreeMap<String, String>> = LazyLock::new(|| {
    let table: toml::Table = toml::from_str(build_scripts::MAKEFILE_TOML.body)
        .expect("the embedded Makefile.toml is valid TOML");
    table
        .get("env")
        .and_then(toml::Value::as_table)
        .map(|env| {
            env.iter()
                .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
                .collect()
        })
        .unwrap_or_default()
});

/// The working directory variable cargo-make sets, which `BUILDSYS_ROOT_DIR` is defined from.
const WORKING_DIRECTORY: &str = "CARGO_MAKE_WORKING_DIRECTORY";

/// The value of the `[env]` variable `name`, with `${VAR}` references to other variables
/// expanded and the project root standing in for the cargo-make working directory. `None` when
/// `name`, or a variable it references, has no static value.
pub fn env(name: &str, root: &Path) -> Option<String> {
    expand(ENV.get(name)?, root, 0)
}

/// The `[env]` variable `name` as a path relative to `root`, for the build directories.
pub fn relative_dir(name: &str, root: &Path) -> Option<std::path::PathBuf> {
    let value = env(name, root)?;
    Path::new(&value)
        .strip_prefix(root)
        .ok()
        .map(Path::to_path_buf)
}

fn expand(value: &str, root: &Path, depth: usize) -> Option<String> {
    if depth > 16 {
        return None;
    }
    let mut out = String::new();
    let mut rest = value;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let end = after.find('}')?;
        let var = &after[..end];
        if var == WORKING_DIRECTORY {
            out.push_str(&root.to_string_lossy());
        } else {
            out.push_str(&expand(ENV.get(var)?, root, depth + 1)?);
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    Some(out)
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn expands_paths_against_the_root() {
        let root = Path::new("/work/project");
        assert_eq!(
            env("BUILDSYS_PACKAGES_DIR", root).as_deref(),
            Some("/work/project/build/rpms")
        );
        assert_eq!(
            relative_dir("BUILDSYS_KITS_DIR", root),
            Some("build/kits".into())
        );
        assert!(env("BUILDSYS_ARCH", root).is_none(), "a script variable");
        assert!(env("NO_SUCH_VARIABLE", root).is_none());
        assert!(
            env("BUILDSYS_LOOKASIDE_CACHE", root).is_some_and(|url| url.starts_with("https://"))
        );
    }
}
