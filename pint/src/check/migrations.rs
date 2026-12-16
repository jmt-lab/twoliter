//! `pint check migrations`: a port of twoliter's `check-migrations` task, which checks that
//! `Release.toml`'s version, its declared migrations, the migration crates in
//! `sources/settings-migrations/`, and the version transitions agree. The checks, their order,
//! and their messages are the task's.

use regex::Regex;
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::path::Path;

/// What the check found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// The project has no (or an empty) `Release.toml`.
    Skipped,
    /// The problems found, none when it passed.
    Checked(Vec<String>),
}

/// The check failed before checking anything.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionUnknown;

impl std::fmt::Display for VersionUnknown {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Cannot determine current Bottlerocket version.")
    }
}

fn read(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

fn parse_version(v: &str) -> Option<(u64, u64, u64)> {
    let mut parts = v.split('.').map(|p| p.parse::<u64>().ok());
    let version = (parts.next()??, parts.next()??, parts.next()??);
    parts.next().is_none().then_some(version)
}

/// Orders transitions as `sort -V` orders the `X.Y.Z, A.B.C` lines.
fn version_order(a: &(String, String), b: &(String, String)) -> Ordering {
    let key = |(from, to): &(String, String)| (parse_version(from), parse_version(to));
    key(a).cmp(&key(b))
}

/// Runs the checks on the project at `root`.
pub fn check(root: &Path) -> Result<Outcome, VersionUnknown> {
    let release = root.join("Release.toml");
    let Some(release_toml) = read(&release).filter(|s| !s.is_empty()) else {
        return Ok(Outcome::Skipped);
    };
    let mut problems = Vec::new();

    // `grep -Po '(?<=^version = ")[0-9.]+(?=")'`
    let version = Regex::new(r#"(?m)^version = "([0-9.]+)""#)
        .expect("valid regex")
        .captures(&release_toml)
        .map(|c| c[1].to_string())
        .ok_or(VersionUnknown)?;
    let migrations_root = root
        .join("sources/settings-migrations")
        .join(format!("v{version}"));
    let in_sources = format!("settings-migrations/v{version}");

    // First pass: every migration listed in Release.toml.
    let listed = Regex::new(&format!(
        r#""migrate_v{}_([^"]+).lz4""#,
        regex::escape(&version)
    ))
    .expect("valid regex");
    let migrations: Vec<String> = listed
        .captures_iter(&release_toml)
        .map(|c| c[1].to_string())
        .collect();
    let sources_toml = read(&root.join("sources/Cargo.toml")).unwrap_or_default();
    let sources_lock = read(&root.join("sources/Cargo.lock")).unwrap_or_default();
    for name in &migrations {
        let dir = migrations_root.join(name);
        if !dir.is_dir() {
            problems.push(format!("Migration '{name}' does not exist"));
            continue;
        }
        let named = format!("name = \"{name}\"");
        if !read(&dir.join("Cargo.toml")).is_some_and(|t| t.contains(&named)) {
            problems.push(format!(
                "Migration '{name}' is named differently in its Cargo.toml"
            ));
        }
        if !sources_toml.contains(&format!("{in_sources}/{name}")) {
            problems.push(format!(
                "Migration '{name}' is missing in sources/Cargo.toml"
            ));
        }
        if !sources_lock.contains(&named) {
            problems.push(format!(
                "Migration '{name}' is missing in sources/Cargo.lock"
            ));
        }
    }

    // Second pass: migrations that exist but are not listed (`comm -13` of the sorted lists).
    if migrations_root.is_dir() {
        let mut listed: BTreeMap<&str, usize> = BTreeMap::new();
        for name in &migrations {
            *listed.entry(name.as_str()).or_default() += 1;
        }
        let mut existing: Vec<String> = std::fs::read_dir(&migrations_root)
            .into_iter()
            .flatten()
            .filter_map(|e| e.ok())
            .filter(|e| e.path().is_dir())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        existing.sort();
        for name in existing {
            match listed.get_mut(name.as_str()) {
                Some(count) if *count > 0 => *count -= 1,
                _ => problems.push(format!(
                    "Migration '{name}' is missing a declaration in Release.toml"
                )),
            }
        }
    }

    // Third pass: the version transitions.
    let transition = Regex::new(r"\(([0-9]+\.[0-9]+\.[0-9]+),\s*([0-9]+\.[0-9]+\.[0-9]+)\)")
        .expect("valid regex");
    let mut transitions: Vec<(String, String)> = transition
        .captures_iter(&release_toml)
        .map(|c| (c[1].to_string(), c[2].to_string()))
        .collect();
    transitions.sort_by(version_order);
    let mut prev_to: Option<String> = None;
    for (from, to) in &transitions {
        // Check 1: no gaps in the chain.
        if let Some(prev) = &prev_to
            && prev != from
        {
            problems.push(format!("Missing version transition: ({prev}, {from})"));
        }
        // Check 2: each transition increments one version. The regex matches any digit run, so
        // a component may not fit in (or have a successor in) a u64.
        let in_range = |v: &str| parse_version(v).filter(|&(a, b, c)| a.max(b).max(c) < u64::MAX);
        let (Some((fmaj, fmin, fpat)), Some((tmaj, tmin, tpat))) = (in_range(from), in_range(to))
        else {
            problems.push(format!("Version out of range in transition ({from}, {to})"));
            prev_to = Some(to.clone());
            continue;
        };
        if fmaj == tmaj {
            if fmin == tmin {
                if tpat != fpat + 1 {
                    problems.push(format!(
                        "Skipped version in transition ({from}, {to}) - expected \
                         {fmaj}.{fmin}.{}",
                        fpat + 1
                    ));
                }
            } else if tmin != fmin + 1 || tpat != 0 {
                problems.push(format!(
                    "Skipped version in transition ({from}, {to}) - expected {fmaj}.{}.0",
                    fmin + 1
                ));
            }
        } else if tmaj != fmaj + 1 || tmin != 0 || tpat != 0 {
            problems.push(format!(
                "Skipped version in transition ({from}, {to}) - expected {}.0.0",
                fmaj + 1
            ));
        }
        prev_to = Some(to.clone());
    }
    // Check 3: the chain ends at the current version.
    if let Some(prev) = &prev_to
        && prev != &version
    {
        problems.push(format!(
            "Last transition ends at {prev}, but current version is {version}"
        ));
    }
    Ok(Outcome::Checked(problems))
}

/// The report the task prints when it finds problems.
pub fn report(problems: &[String]) -> String {
    let mut out = format!(
        "Found {} problem(s) with data store migrations:\n",
        problems.len()
    );
    for p in problems {
        out.push_str(&format!("    - {p}\n"));
    }
    out
}

#[cfg(test)]
mod test {
    use super::*;

    /// A project with migration `m1` declared, built, and registered for 1.1.0.
    fn project(release: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("Release.toml"), release).unwrap();
        let m = root.join("sources/settings-migrations/v1.1.0/m1");
        std::fs::create_dir_all(&m).unwrap();
        std::fs::write(m.join("Cargo.toml"), "[package]\nname = \"m1\"\n").unwrap();
        std::fs::write(
            root.join("sources/Cargo.toml"),
            "members = [\"settings-migrations/v1.1.0/m1\"]\n",
        )
        .unwrap();
        std::fs::write(root.join("sources/Cargo.lock"), "name = \"m1\"\n").unwrap();
        dir
    }

    const GOOD: &str = r#"version = "1.1.0"

[migrations]
"(1.0.0, 1.0.1)" = []
"(1.0.1, 1.1.0)" = ["migrate_v1.1.0_m1.lz4"]
"#;

    fn problems(root: &Path) -> Vec<String> {
        match check(root).unwrap() {
            Outcome::Checked(p) => p,
            Outcome::Skipped => panic!("skipped"),
        }
    }

    #[test]
    fn passes_a_consistent_project() {
        let dir = project(GOOD);
        assert_eq!(problems(dir.path()), Vec::<String>::new());
    }

    #[test]
    fn skips_without_release_toml() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(check(dir.path()).unwrap(), Outcome::Skipped);
        std::fs::write(dir.path().join("Release.toml"), "").unwrap();
        assert_eq!(check(dir.path()).unwrap(), Outcome::Skipped);
    }

    #[test]
    fn needs_a_version() {
        let dir = project("[migrations]\n");
        assert_eq!(check(dir.path()), Err(VersionUnknown));
    }

    /// Each problem the task reports, with its message.
    #[test]
    fn reports_each_problem() {
        let dir = project(&GOOD.replace(
            r#"["migrate_v1.1.0_m1.lz4"]"#,
            r#"["migrate_v1.1.0_m1.lz4", "migrate_v1.1.0_gone.lz4"]"#,
        ));
        let root = dir.path();
        let m2 = root.join("sources/settings-migrations/v1.1.0/m2");
        std::fs::create_dir_all(&m2).unwrap();
        assert_eq!(
            problems(root),
            vec![
                "Migration 'gone' does not exist",
                "Migration 'm2' is missing a declaration in Release.toml",
            ]
        );

        let dir2 = project(GOOD);
        let root2 = dir2.path();
        std::fs::write(
            root2.join("sources/settings-migrations/v1.1.0/m1/Cargo.toml"),
            "name = \"other\"\n",
        )
        .unwrap();
        std::fs::write(root2.join("sources/Cargo.toml"), "").unwrap();
        std::fs::write(root2.join("sources/Cargo.lock"), "").unwrap();
        assert_eq!(
            problems(root2),
            vec![
                "Migration 'm1' is named differently in its Cargo.toml",
                "Migration 'm1' is missing in sources/Cargo.toml",
                "Migration 'm1' is missing in sources/Cargo.lock",
            ]
        );
    }

    #[test]
    fn reports_transition_problems() {
        let dir = project(
            r#"version = "2.0.0"

[migrations]
"(1.0.0, 1.0.2)" = []
"(1.1.0, 1.3.0)" = []
"(1.3.0, 3.0.0)" = []
"(1.0.2, 1.1.0)" = []
"#,
        );
        let root = dir.path();
        // m1 is for 1.1.0, so it is not declared for 2.0.0.
        std::fs::remove_dir_all(root.join("sources/settings-migrations/v1.1.0")).unwrap();
        assert_eq!(
            problems(root),
            vec![
                "Skipped version in transition (1.0.0, 1.0.2) - expected 1.0.1",
                "Skipped version in transition (1.1.0, 1.3.0) - expected 1.2.0",
                "Skipped version in transition (1.3.0, 3.0.0) - expected 2.0.0",
                "Last transition ends at 3.0.0, but current version is 2.0.0",
            ]
        );
        let gap = project(
            r#"version = "1.1.0"
"(1.0.0, 1.0.1)" = []
"(1.0.2, 1.1.0)" = ["migrate_v1.1.0_m1.lz4"]
"#,
        );
        assert_eq!(
            problems(gap.path()),
            // A minor bump resets the patch, so (1.0.2, 1.1.0) is fine.
            vec!["Missing version transition: (1.0.1, 1.0.2)"]
        );
        let huge = project(
            r#"version = "1.0.1"
"(1.0.0, 1.0.1)" = []
"(1.0.1, 1.0.99999999999999999999)" = []
"#,
        );
        assert_eq!(
            problems(huge.path()),
            vec![
                "Version out of range in transition (1.0.1, 1.0.99999999999999999999)",
                "Last transition ends at 1.0.99999999999999999999, but current version is 1.0.1",
            ]
        );
    }

    #[test]
    fn reports_like_the_task() {
        assert_eq!(
            report(&["a".to_string(), "b".to_string()]),
            "Found 2 problem(s) with data store migrations:\n    - a\n    - b\n"
        );
    }

    /// `sort -V` order, not string order.
    #[test]
    fn sorts_transitions_by_version() {
        let mut t = [
            ("1.10.0".to_string(), "1.11.0".to_string()),
            ("1.9.0".to_string(), "1.10.0".to_string()),
        ];
        t.sort_by(version_order);
        assert_eq!(t[0].0, "1.9.0");
    }
}
