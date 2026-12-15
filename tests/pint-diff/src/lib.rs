//! Compares two builds of one project in twoliter's `build/` layout (docs/pint/11 §3), limited to
//! what phase 2 produces:
//!
//! - RPMs, under `build/rpms/` and in each kit: matched by `NAME.ARCH`, then their headers
//!   (`rpm -qp --qf`: name, epoch, version, release, requires, provides) and payloads (the
//!   `rpm2cpio` stream: every file with its mode and sha256).
//! - Kits, under `build/kits/<kit>/<arch>/`: the package set of `repodata` `primary.xml`, and
//!   the layer digests of the kit's OCI archive when both builds wrote one.
//! - Variant images, under `build/images/<arch>-<variant>/latest/`: `reprosys`'s comparison of
//!   the OS and data images (raw `.img.lz4`, or `.qcow2`/`.vmdk` converted with `qemu-img`).
//! - Beside them: each EIF's `eif-builder describe` summary, `pcr-predictions.json`, and the
//!   migrations and kmod kit archives (member paths, modes, and digests) or their
//!   `.no-migrations` / `.no-kmod-kit` markers.
//!
//! Known nondeterminism is normalized: the build timestamp of the `.<timestamp>.<build-id>.br1`
//! dist tag in RPM releases. Anything else that differs is reported.

pub mod run;

use anyhow::{bail, Context, Result};
use pint::cli::export::{LegacyLayout, LATEST};
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::LazyLock;

/// What was compared, and what differed.
#[derive(Debug, Default)]
pub struct Report {
    pub compared: Vec<String>,
    pub differences: Vec<String>,
    /// Artifacts one build has that cannot be compared yet.
    pub skipped: Vec<String>,
}

impl Report {
    fn same(&mut self, what: impl Into<String>) {
        self.compared.push(what.into());
    }

    fn differ(&mut self, what: impl Into<String>) {
        self.differences.push(what.into());
    }
}

/// Compares the builds under the project roots `expected` and `actual` for `arch`.
pub fn diff(expected: &Path, actual: &Path, arch: &str) -> Result<Report> {
    let (e, a) = (LegacyLayout::new(expected), LegacyLayout::new(actual));
    let mut report = Report::default();
    diff_rpm_dirs(&mut report, "build/rpms", &e.packages, &a.packages)?;
    diff_kits(&mut report, &e, &a, arch)?;
    diff_images(&mut report, &e, &a, arch)?;
    Ok(report)
}

/// The entries of `dir`, sorted; none when it does not exist.
pub(crate) fn entries(dir: &Path) -> Result<Vec<PathBuf>> {
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
        out.push(entry?.path());
    }
    out.sort();
    Ok(out)
}

fn names(paths: &[PathBuf]) -> BTreeSet<String> {
    paths
        .iter()
        .filter_map(|p| p.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .collect()
}

/// Reports names only one side has; returns the shared ones.
fn pair(report: &mut Report, what: &str, e: &[PathBuf], a: &[PathBuf]) -> BTreeSet<String> {
    let (e, a) = (names(e), names(a));
    for only in e.difference(&a) {
        report.differ(format!("{what}/{only}: only in the expected build"));
    }
    for only in a.difference(&e) {
        report.differ(format!("{what}/{only}: only in the actual build"));
    }
    e.intersection(&a).cloned().collect()
}

fn output(cmd: &mut Command) -> Result<Vec<u8>> {
    let out = cmd.output().with_context(|| format!("running {cmd:?}"))?;
    if !out.status.success() {
        bail!("{cmd:?} failed: {}", String::from_utf8_lossy(&out.stderr));
    }
    Ok(out.stdout)
}

const RPM_HEADER: &str = "%{NAME} %{EPOCHNUM}:%{VERSION}-%{RELEASE}.%{ARCH}\n\
    [requires %{REQUIRENAME} %{REQUIREFLAGS:depflags} %{REQUIREVERSION}\n]\
    [provides %{PROVIDENAME} %{PROVIDEFLAGS:depflags} %{PROVIDEVERSION}\n]";

/// The build timestamp of the dist tag `rpmbuild-package` defines, `.<timestamp>.<build-id>.br1`,
/// so that a 10-digit version elsewhere still compares.
static TIMESTAMP: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b1\d{9}(\.[0-9A-Za-z_]+\.br\d+)\b").unwrap());
const TIMESTAMP_REPLACEMENT: &str = "<timestamp>$1";

/// The RPM files under `dir`, recursively, by `NAME.ARCH`.
fn rpms(dir: &Path) -> Result<BTreeMap<String, PathBuf>> {
    let mut out = BTreeMap::new();
    for path in entries(dir)? {
        if path.is_dir() {
            out.extend(rpms(&path)?);
        } else if path.extension().is_some_and(|e| e == "rpm") {
            let key = output(
                Command::new("rpm")
                    .args(["-qp", "--qf", "%{NAME}.%{ARCH}"])
                    .arg(&path),
            )?;
            out.insert(String::from_utf8_lossy(&key).into_owned(), path);
        }
    }
    Ok(out)
}

/// The header fields of an RPM that must match, with timestamps normalized.
fn rpm_header(path: &Path) -> Result<String> {
    let header = output(
        Command::new("rpm")
            .args(["-qp", "--qf", RPM_HEADER])
            .arg(path),
    )?;
    Ok(TIMESTAMP
        .replace_all(&String::from_utf8_lossy(&header), TIMESTAMP_REPLACEMENT)
        .into_owned())
}

/// The payload of an RPM: each file of its `rpm2cpio` stream with its mode and sha256.
fn rpm_payload(path: &Path) -> Result<Vec<String>> {
    let cpio = output(Command::new("rpm2cpio").arg(path))?;
    cpio_files(&cpio).with_context(|| format!("reading the payload of {}", path.display()))
}

/// Each file of a `newc` cpio stream, as `<name> <mode> <sha256>`, sorted.
fn cpio_files(cpio: &[u8]) -> Result<Vec<String>> {
    let mut files = Vec::new();
    let mut rest = cpio;
    // The "newc" format: a 110-byte ASCII header, the NUL-terminated name padded to 4 bytes,
    // then the data padded to 4 bytes, ending with `TRAILER!!!`.
    let hex =
        |b: &[u8]| u64::from_str_radix(std::str::from_utf8(b).unwrap_or("0"), 16).unwrap_or(0);
    let pad = |n: usize| (4 - n % 4) % 4;
    while rest.len() >= 110 {
        let header = &rest[..110];
        if &header[..6] != b"070701" && &header[..6] != b"070702" {
            bail!("unexpected cpio header");
        }
        let mode = hex(&header[14..22]);
        let size = hex(&header[54..62]) as usize;
        let name_len = hex(&header[94..102]) as usize;
        let name_end = 110 + name_len;
        let name = String::from_utf8_lossy(&rest[110..name_end - 1]).into_owned();
        let data_start = name_end + pad(name_end);
        if name == "TRAILER!!!" {
            break;
        }
        let data = rest
            .get(data_start..data_start + size)
            .context("truncated cpio stream")?;
        use sha2_0_11::Digest;
        let digest = hex_encode(&sha2_0_11::Sha256::digest(data));
        files.push(format!("{name} {mode:o} {digest}"));
        let next = data_start + size;
        rest = &rest[(next + pad(next)).min(rest.len())..];
    }
    files.sort();
    Ok(files)
}

fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The first line that differs between `e` and `a`.
fn first_difference(e: &[String], a: &[String]) -> String {
    for (x, y) in e.iter().zip(a) {
        if x != y {
            return format!("expected `{x}`, got `{y}`");
        }
    }
    format!("{} lines expected, {} got", e.len(), a.len())
}

fn diff_rpm_dirs(report: &mut Report, what: &str, e: &Path, a: &Path) -> Result<()> {
    let (e, a) = (rpms(e)?, rpms(a)?);
    let (ek, ak): (BTreeSet<&String>, BTreeSet<&String>) = (e.keys().collect(), a.keys().collect());
    for only in ek.difference(&ak) {
        report.differ(format!("{what}: RPM {only} only in the expected build"));
    }
    for only in ak.difference(&ek) {
        report.differ(format!("{what}: RPM {only} only in the actual build"));
    }
    for key in ek.intersection(&ak) {
        let (ep, ap) = (&e[*key], &a[*key]);
        let lines = |s: String| s.lines().map(str::to_string).collect::<Vec<_>>();
        let (eh, ah) = (lines(rpm_header(ep)?), lines(rpm_header(ap)?));
        if eh != ah {
            report.differ(format!(
                "{what}: RPM {key} header: {}",
                first_difference(&eh, &ah)
            ));
            continue;
        }
        let (ef, af) = (rpm_payload(ep)?, rpm_payload(ap)?);
        if ef != af {
            report.differ(format!(
                "{what}: RPM {key} payload: {}",
                first_difference(&ef, &af)
            ));
            continue;
        }
        report.same(format!("{what}: RPM {key}"));
    }
    Ok(())
}

static PRIMARY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?s)<data type="primary">.*?<location href="([^"]+)""#).unwrap()
});
static PACKAGE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?s)<package type="rpm">.*?<name>([^<]*)</name>.*?<arch>([^<]*)</arch>.*?<version epoch="([^"]*)" ver="([^"]*)" rel="([^"]*)"/>"#,
    )
    .unwrap()
});

fn decompress(path: &Path) -> Result<String> {
    let file = std::fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut body = String::new();
    match path.extension().and_then(|e| e.to_str()) {
        Some("gz") => flate2::read::GzDecoder::new(file).read_to_string(&mut body),
        Some("zst") => zstd::Decoder::new(file)?.read_to_string(&mut body),
        _ => std::io::BufReader::new(file).read_to_string(&mut body),
    }
    .with_context(|| format!("reading {}", path.display()))?;
    Ok(body)
}

/// The packages `repodata/primary.xml` of the repository at `repo` lists, as
/// `name-epoch:version-release.arch`, with timestamps normalized.
fn primary_packages(repo: &Path) -> Result<BTreeSet<String>> {
    let repomd = std::fs::read_to_string(repo.join("repodata/repomd.xml"))
        .with_context(|| format!("reading the repodata of {}", repo.display()))?;
    let href = PRIMARY
        .captures(&repomd)
        .with_context(|| format!("{}: repomd.xml has no primary data", repo.display()))?[1]
        .to_string();
    let primary = decompress(&repo.join(href))?;
    Ok(PACKAGE
        .captures_iter(&primary)
        .map(|c| {
            let nevra = format!("{}-{}:{}-{}.{}", &c[1], &c[3], &c[4], &c[5], &c[2]);
            TIMESTAMP
                .replace_all(&nevra, TIMESTAMP_REPLACEMENT)
                .into_owned()
        })
        .collect())
}
/// The ordered layer digests of each image manifest in the OCI archive at `path`, keyed by its
/// platform (`os/architecture`), or by its digest when it has none. The order matters: it is
/// part of the manifest digest that a `Twoliter.lock` pins.
fn oci_layers(path: &Path) -> Result<BTreeMap<String, Vec<String>>> {
    let mut blobs: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let file = std::fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut archive = tar::Archive::new(file);
    for entry in archive.entries()? {
        let mut entry = entry?;
        let name = entry
            .path()?
            .to_string_lossy()
            .trim_start_matches("./")
            .to_string();
        if name == "index.json" || name.starts_with("blobs/") && entry.size() < 16 << 20 {
            let mut body = Vec::new();
            entry.read_to_end(&mut body)?;
            blobs.insert(name, body);
        }
    }
    let json = |name: &str| -> Result<serde_json::Value> {
        let body = blobs
            .get(name)
            .with_context(|| format!("{}: no {name}", path.display()))?;
        Ok(serde_json::from_slice(body)?)
    };
    let blob = |digest: &str| format!("blobs/{}", digest.replacen(':', "/", 1));
    let descriptors = |doc: &serde_json::Value| -> Vec<(String, String)> {
        doc["manifests"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|m| {
                let digest = m["digest"].as_str()?.to_string();
                let platform = &m["platform"];
                let key = match (platform["os"].as_str(), platform["architecture"].as_str()) {
                    (Some(os), Some(arch)) => format!("{os}/{arch}"),
                    _ => digest.clone(),
                };
                Some((key, digest))
            })
            .collect()
    };
    let mut manifests = BTreeMap::new();
    let mut queue = descriptors(&json("index.json")?);
    while let Some((key, digest)) = queue.pop() {
        let doc = json(&blob(&digest))?;
        queue.extend(descriptors(&doc));
        if let Some(layers) = doc["layers"].as_array() {
            let layers = layers
                .iter()
                .filter_map(|l| l["digest"].as_str().map(str::to_string))
                .collect();
            manifests.insert(key, layers);
        }
    }
    Ok(manifests)
}

/// How the manifests of two OCI archives differ, or `None` when they have the same layers in
/// the same order.
fn oci_difference(
    e: &BTreeMap<String, Vec<String>>,
    a: &BTreeMap<String, Vec<String>>,
) -> Option<String> {
    if e == a {
        return None;
    }
    if e.keys().ne(a.keys()) {
        return Some(format!(
            "manifests for {:?} and {:?}",
            e.keys().collect::<Vec<_>>(),
            a.keys().collect::<Vec<_>>()
        ));
    }
    let sorted = |layers: &[String]| layers.iter().cloned().collect::<BTreeSet<_>>();
    let reordered = e.iter().all(|(k, layers)| sorted(layers) == sorted(&a[k]));
    Some(if reordered {
        "the same layers in a different order".to_string()
    } else {
        "different layer digests".to_string()
    })
}

fn diff_kits(report: &mut Report, e: &LegacyLayout, a: &LegacyLayout, arch: &str) -> Result<()> {
    let (ek, ak) = (entries(&e.kits)?, entries(&a.kits)?);
    for kit in pair(report, "build/kits", &ek, &ak) {
        let what = format!("build/kits/{kit}/{arch}");
        let (er, ar) = (e.kit_dir(&kit, arch), a.kit_dir(&kit, arch));
        diff_rpm_dirs(report, &what, &er, &ar)?;
        let (ep, ap) = (primary_packages(&er)?, primary_packages(&ar)?);
        if ep == ap {
            report.same(format!("{what}: primary.xml package set"));
        } else {
            let missing: Vec<_> = ep.symmetric_difference(&ap).collect();
            report.differ(format!(
                "{what}: primary.xml package sets differ in {missing:?}"
            ));
        }
        let archives = |dir: &Path| -> Result<BTreeSet<String>> {
            Ok(names(&entries(dir)?)
                .into_iter()
                .filter(|n| n.ends_with(".tar"))
                .collect())
        };
        let kit_dir = |l: &LegacyLayout| l.kit_dir(&kit, arch).parent().unwrap().to_path_buf();
        let (ea, aa) = (archives(&kit_dir(e))?, archives(&kit_dir(a))?);
        for name in ea.union(&aa) {
            let what = format!("build/kits/{kit}/{name}");
            match (ea.contains(name), aa.contains(name)) {
                (true, true) => {
                    let (el, al) = (
                        oci_layers(&kit_dir(e).join(name))?,
                        oci_layers(&kit_dir(a).join(name))?,
                    );
                    match oci_difference(&el, &al) {
                        None => report.same(format!("{what}: OCI layers")),
                        Some(how) => report.differ(format!("{what}: OCI archives have {how}")),
                    }
                }
                // `twoliter publish-kit` pushes this archive, so both builds must write it.
                (true, false) => report.differ(format!("{what}: only in the expected build")),
                _ => report.differ(format!("{what}: only in the actual build")),
            }
        }
    }
    Ok(())
}

/// The disk image formats `rpm2img` writes, by `OUTPUT_FMT`.
const IMAGE_SUFFIXES: [&str; 3] = [".img.lz4", ".qcow2", ".vmdk"];

/// The OS and data images in a variant's image directory.
fn images(dir: &Path) -> Result<(Option<PathBuf>, Option<PathBuf>)> {
    let mut os = None;
    let mut data = None;
    for path in entries(dir)? {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let Some(stem) = IMAGE_SUFFIXES.iter().find_map(|s| name.strip_suffix(s)) else {
            continue;
        };
        if stem.ends_with("-data") {
            data = Some(path);
        } else if !name.contains("-boot.") && !name.contains("-root.") {
            os = Some(path);
        }
    }
    Ok((os, data))
}

/// The raw disk image of `path`, written to `dir`: decompressed, or converted by `qemu-img` as
/// `imghelper`'s `decompress_image` does.
fn raw_image(path: &Path, dir: &Path) -> Result<PathBuf> {
    let name = path.file_name().unwrap().to_string_lossy().into_owned();
    if let Some(stem) = name.strip_suffix(".lz4") {
        let out = dir.join(stem);
        output(
            Command::new("lz4")
                .args(["-d", "-f", "-q"])
                .arg(path)
                .arg(&out),
        )?;
        return Ok(out);
    }
    let (stem, format) = name
        .rsplit_once('.')
        .with_context(|| format!("{}: no image format", path.display()))?;
    let out = dir.join(format!("{stem}.img"));
    output(
        Command::new("qemu-img")
            .args(["convert", "-f", format, "-O", "raw"])
            .arg(path)
            .arg(&out),
    )?;
    Ok(out)
}

fn diff_images(report: &mut Report, e: &LegacyLayout, a: &LegacyLayout, arch: &str) -> Result<()> {
    let prefix = format!("{arch}-");
    let only_arch = |paths: Vec<PathBuf>| -> Vec<PathBuf> {
        paths
            .into_iter()
            .filter(|p| {
                p.file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with(&prefix))
            })
            .collect()
    };
    let (ev, av) = (
        only_arch(entries(&e.images)?),
        only_arch(entries(&a.images)?),
    );
    for variant in pair(report, "build/images", &ev, &av) {
        let what = format!("build/images/{variant}/{LATEST}");
        let (ed, ad) = (
            e.images.join(&variant).join(LATEST),
            a.images.join(&variant).join(LATEST),
        );
        diff_variant_files(report, &what, &ed, &ad)?;
        let ((eo, edata), (ao, adata)) = (images(&ed)?, images(&ad)?);
        let (eo, ao) = match (eo, ao) {
            (Some(eo), Some(ao)) => (eo, ao),
            (None, None) => {
                report
                    .skipped
                    .push(format!("{what}: no OS image in either build"));
                continue;
            }
            (Some(_), None) => {
                report.differ(format!(
                    "{what}: the OS image is only in the expected build"
                ));
                continue;
            }
            (None, Some(_)) => {
                report.differ(format!("{what}: the OS image is only in the actual build"));
                continue;
            }
        };
        let tmp = tempfile::tempdir()?;
        let (ex, ax) = (tmp.path().join("expected"), tmp.path().join("actual"));
        std::fs::create_dir_all(&ex)?;
        std::fs::create_dir_all(&ax)?;
        let (eo, ao) = (raw_image(&eo, &ex)?, raw_image(&ao, &ax)?);
        let edata = edata.map(|p| raw_image(&p, &ex)).transpose()?;
        let adata = adata.map(|p| raw_image(&p, &ax)).transpose()?;
        let result = reprosys::compare_images(&eo, &ao, edata.as_deref(), adata.as_deref())
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        if result.verdict == reprosys::Verdict::Verified {
            report.same(format!("{what}: images"));
        } else {
            let failed: Vec<String> = std::iter::once(&result.os)
                .chain(result.data.as_ref())
                .flat_map(|r| r.regions.iter())
                .filter(|r| r.failed())
                .map(|r| r.name.clone())
                .collect();
            report.differ(format!("{what}: images differ in {failed:?}"));
        }
    }
    Ok(())
}

/// The regular files in `dir` whose names end with `suffix`, by name. Links, such as the
/// unversioned names the scripts add, are left out.
fn files_ending(dir: &Path, suffix: &str) -> Result<BTreeMap<String, PathBuf>> {
    let mut out = BTreeMap::new();
    for path in entries(dir)? {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if name.ends_with(suffix) && !path.is_symlink() && path.is_file() {
            out.insert(name, path);
        }
    }
    Ok(out)
}

/// `eif-builder describe` of the EIF at `path`, with the sha256 of each section's contents,
/// without what names the tool that built it: `BuildToolVersion` (twoliter's version, or
/// pint's), and so the METADATA section's size, and the SIGNATURE section's size, which varies
/// with the signature. Those two sections are not hashed; the metadata is compared as `describe`
/// decodes it.
fn eif_summary(path: &Path) -> Result<serde_json::Value> {
    use sha2_0_11::{Digest, Sha256};
    let mut value = eif_builder::describe_eif(path)
        .map_err(|e| anyhow::anyhow!("describing {}: {e}", path.display()))?;
    let body = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    let sections = eif_builder::read_sections(&body)
        .map_err(|e| anyhow::anyhow!("reading the sections of {}: {e}", path.display()))?;
    let summaries = value["sections"]
        .as_array_mut()
        .with_context(|| format!("describing {}: no sections", path.display()))?;
    for (summary, section) in summaries.iter_mut().zip(&sections) {
        if !matches!(summary["type"].as_str(), Some("METADATA" | "SIGNATURE")) {
            summary["sha256"] = hex(&Sha256::digest(&section.data)).into();
        }
    }
    fn strip(value: &mut serde_json::Value) {
        match value {
            serde_json::Value::Object(map) => {
                map.remove("BuildToolVersion");
                if matches!(
                    map.get("type").and_then(|t| t.as_str()),
                    Some("METADATA" | "SIGNATURE")
                ) {
                    map.remove("size");
                }
                map.values_mut().for_each(strip);
            }
            serde_json::Value::Array(items) => items.iter_mut().for_each(strip),
            _ => {}
        }
    }
    strip(&mut value);
    Ok(value)
}

/// Every member of the tar archive at `path`, `xz`-compressed when its name says so, as
/// `<path> <mode> <sha256>` for files and `<path> <mode> -> <target>` for links, sorted.
fn archive_members(path: &Path) -> Result<Vec<String>> {
    use sha2_0_11::{Digest, Sha256};
    let body = if path.extension().is_some_and(|e| e == "xz") {
        output(Command::new("xz").args(["-dc"]).arg(path))?
    } else {
        std::fs::read(path).with_context(|| format!("reading {}", path.display()))?
    };
    let mut members = Vec::new();
    let mut archive = tar::Archive::new(body.as_slice());
    for entry in archive.entries()? {
        let mut entry = entry?;
        let name = entry.path()?.display().to_string();
        let mode = entry.header().mode()?;
        let line = match entry.link_name()? {
            Some(target) => format!("{name} {mode:o} -> {}", target.display()),
            None => {
                let mut data = Vec::new();
                entry.read_to_end(&mut data)?;
                format!("{name} {mode:o} {}", hex(&Sha256::digest(&data)))
            }
        };
        members.push(line);
    }
    members.sort();
    Ok(members)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Compares the files of the variant directories `e` and `a` other than the disk images.
fn diff_variant_files(report: &mut Report, what: &str, e: &Path, a: &Path) -> Result<()> {
    for marker in [".no-migrations", ".no-kmod-kit"] {
        match (e.join(marker).exists(), a.join(marker).exists()) {
            (true, true) => report.same(format!("{what}: {marker}")),
            (false, false) => {}
            (true, false) => {
                report.differ(format!("{what}: {marker} is only in the expected build"))
            }
            (false, true) => report.differ(format!("{what}: {marker} is only in the actual build")),
        }
    }
    type Summary = fn(&Path) -> Result<String>;
    let kinds: [(&str, Summary); 4] = [
        (".eif", |p| Ok(eif_summary(p)?.to_string())),
        ("pcr-predictions.json", |p| {
            let body = std::fs::read(p).with_context(|| format!("reading {}", p.display()))?;
            let value: serde_json::Value = serde_json::from_slice(&body)
                .with_context(|| format!("parsing {}", p.display()))?;
            Ok(value.to_string())
        }),
        ("-migrations.tar", |p| Ok(archive_members(p)?.join("\n"))),
        ("-kmod-kit.tar.xz", |p| Ok(archive_members(p)?.join("\n"))),
    ];
    for (suffix, summary) in kinds {
        let (ef, af) = (files_ending(e, suffix)?, files_ending(a, suffix)?);
        let (en, an): (BTreeSet<&String>, BTreeSet<&String>) =
            (ef.keys().collect(), af.keys().collect());
        for only in en.difference(&an) {
            report.differ(format!("{what}/{only}: only in the expected build"));
        }
        for only in an.difference(&en) {
            report.differ(format!("{what}/{only}: only in the actual build"));
        }
        for name in en.intersection(&an) {
            if summary(&ef[*name])? == summary(&af[*name])? {
                report.same(format!("{what}/{name}"));
            } else {
                report.differ(format!("{what}/{name}: contents differ"));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn primary_packages_are_parsed() {
        let dir = tempfile::tempdir().unwrap();
        let repodata = dir.path().join("repodata");
        std::fs::create_dir_all(&repodata).unwrap();
        std::fs::write(
            repodata.join("repomd.xml"),
            r#"<repomd><data type="filelists"><location href="repodata/f.xml"/></data>
               <data type="primary"><location href="repodata/p.xml"/></data></repomd>"#,
        )
        .unwrap();
        std::fs::write(
            repodata.join("p.xml"),
            r#"<metadata><package type="rpm"><name>bottlerocket-a</name><arch>x86_64</arch>
               <version epoch="0" ver="1.0" rel="1700000000.abcd.br1"/></package></metadata>"#,
        )
        .unwrap();
        assert_eq!(
            primary_packages(dir.path()).unwrap(),
            BTreeSet::from(["bottlerocket-a-0:1.0-<timestamp>.abcd.br1.x86_64".to_string()])
        );
    }

    #[test]
    fn cpio_files_lists_modes_and_digests() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a"), "hello\n").unwrap();
        std::fs::create_dir(dir.path().join("d")).unwrap();
        let mut child = Command::new("cpio")
            .args(["-o", "-H", "newc", "--quiet"])
            .current_dir(dir.path())
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        use std::io::Write;
        child.stdin.take().unwrap().write_all(b"a\nd\n").unwrap();
        let out = child.wait_with_output().unwrap();
        let files = cpio_files(&out.stdout).unwrap();
        assert_eq!(files.len(), 2, "{files:?}");
        assert!(files[0].starts_with("a 100"), "{files:?}");
        assert!(
            files[0].ends_with("5891b5b522d5df086d0ff0b110fbd9d21bb4fc7163af34d08286a2e846f6be03"),
            "{files:?}"
        );
        assert!(files[1].starts_with("d 40"), "{files:?}");
    }

    /// EIFs are compared by their sections' contents, not only their sizes, and not by the
    /// version of the tool that built them.
    #[test]
    fn eif_summaries_hash_the_sections() {
        let dir = tempfile::tempdir().unwrap();
        let eif = |kernel: &[u8], tool: &str| {
            let name = format!("{}-{tool}", String::from_utf8_lossy(kernel));
            let (kernel_path, out) = (
                dir.path().join(&name),
                dir.path().join(format!("{name}.eif")),
            );
            std::fs::write(&kernel_path, kernel).unwrap();
            eif_builder::build_eif(
                &kernel_path,
                "console=ttyS0",
                &out,
                512 << 20,
                2,
                eif_builder::DEFAULT_PCIE_FLAGS,
                eif_builder::TargetArch::X86_64,
                &eif_builder::MetadataFields {
                    build_tool_version: tool,
                    kernel_version: "6.1",
                    image_version: "",
                    build_time: "",
                },
            )
            .unwrap();
            eif_summary(&out).unwrap()
        };
        let a = eif(b"KERNEL_A", "twoliter-0.1");
        assert_eq!(a, eif(b"KERNEL_A", "pint-0.1"));
        assert_ne!(a, eif(b"KERNEL_B", "twoliter-0.1"));
    }

    #[test]
    fn empty_builds_are_equal() {
        let (e, a) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let report = diff(e.path(), a.path(), "x86_64").unwrap();
        assert!(report.differences.is_empty());
        std::fs::create_dir_all(e.path().join("build/kits/core-kit")).unwrap();
        let report = diff(e.path(), a.path(), "x86_64").unwrap();
        assert_eq!(report.differences.len(), 1, "{report:?}");
    }

    #[test]
    fn only_the_dist_timestamp_is_normalized() {
        let header = "1700000001-1.1700000000.abcd.br1 = 1700000002";
        assert_eq!(
            TIMESTAMP.replace_all(header, TIMESTAMP_REPLACEMENT),
            "1700000001-1.<timestamp>.abcd.br1 = 1700000002"
        );
    }

    #[test]
    fn oci_layer_order_is_compared() {
        let m = |layers: &[&str]| {
            BTreeMap::from([(
                "linux/amd64".to_string(),
                layers.iter().map(|l| l.to_string()).collect::<Vec<_>>(),
            )])
        };
        assert_eq!(oci_difference(&m(&["a", "b"]), &m(&["a", "b"])), None);
        assert_eq!(
            oci_difference(&m(&["a", "b"]), &m(&["b", "a"])).as_deref(),
            Some("the same layers in a different order")
        );
        assert_eq!(
            oci_difference(&m(&["a"]), &m(&["c"])).as_deref(),
            Some("different layer digests")
        );
    }

    #[test]
    fn variant_archives_and_markers_are_compared() {
        let (e, a) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let archive = |dir: &Path, body: &[u8]| {
            let path = dir.join("bottlerocket-v-x86_64-1.0.0-abc-migrations.tar");
            let mut builder = tar::Builder::new(std::fs::File::create(&path).unwrap());
            let mut header = tar::Header::new_gnu();
            header.set_size(body.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder
                .append_data(&mut header, "migrate_v1", body)
                .unwrap();
            builder.finish().unwrap();
            // The unversioned link the script adds is not compared on its own.
            let link = dir.join("bottlerocket-v-x86_64-migrations.tar");
            let _ = std::fs::remove_file(&link);
            std::os::unix::fs::symlink(&path, link).unwrap();
        };
        archive(e.path(), b"one");
        archive(a.path(), b"one");
        std::fs::write(e.path().join(".no-kmod-kit"), "").unwrap();
        std::fs::write(a.path().join(".no-kmod-kit"), "").unwrap();
        let mut report = Report::default();
        diff_variant_files(&mut report, "v", e.path(), a.path()).unwrap();
        assert!(report.differences.is_empty(), "{report:?}");
        assert_eq!(report.compared.len(), 2, "{report:?}");

        archive(a.path(), b"two");
        std::fs::remove_file(a.path().join(".no-kmod-kit")).unwrap();
        let mut report = Report::default();
        diff_variant_files(&mut report, "v", e.path(), a.path()).unwrap();
        assert_eq!(report.differences.len(), 2, "{report:?}");
    }

    #[test]
    fn images_of_every_output_format() {
        let dir = tempfile::tempdir().unwrap();
        for name in [
            "bottlerocket-x.qcow2",
            "bottlerocket-x-data.qcow2",
            "bottlerocket-x-boot.ext4.lz4",
        ] {
            std::fs::write(dir.path().join(name), "").unwrap();
        }
        let (os, data) = images(dir.path()).unwrap();
        assert_eq!(os.unwrap(), dir.path().join("bottlerocket-x.qcow2"));
        assert_eq!(data.unwrap(), dir.path().join("bottlerocket-x-data.qcow2"));
        assert_eq!(images(&dir.path().join("none")).unwrap(), (None, None));
    }
}
