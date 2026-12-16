//! `pint publish kit` against `publish-kit` (docs/pint/12 phase 4, M3): the same kit archives
//! are pushed by `pubsys publish-kit`, with the command line twoliter's task runs (krane), and by
//! `pint publish kit` (ocilot), to a local in-memory registry (`krane registry serve`), and the
//! results are compared.
//!
//! The per-arch manifests are byte-identical. The indexes differ only in the `artifactType`
//! that `crane index append` puts on each descriptor, which ocilot's descriptors lack (see
//! `pint/src/publish/kit.rs`), so the test compares the index without it.
//!
//! Run with `cargo test -p integration-tests -- --ignored pint_publish_kit`. It needs no
//! docker, only a free local port.

use sha2::{Digest, Sha256};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const PINT_PATH: &str = env!("CARGO_BIN_FILE_PINT");
const PUBSYS_PATH: &str = env!("CARGO_BIN_FILE_PUBSYS");
const KIT: &str = "test-kit";
const VERSION: &str = "1.0.0";
const BUILD_ID: &str = "abcdef12";

/// `krane registry serve`, killed on drop.
struct Registry {
    child: Child,
    address: String,
}

impl Registry {
    fn start() -> Self {
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let child = Command::new(krane_bundle::KRANE.path())
            .args(["registry", "serve", "--address", &format!("127.0.0.1:{port}")])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("failed to start krane registry serve");
        let deadline = Instant::now() + Duration::from_secs(30);
        while TcpStream::connect(("127.0.0.1", port)).is_err() {
            assert!(Instant::now() < deadline, "the registry did not start");
            std::thread::sleep(Duration::from_millis(100));
        }
        Self {
            child,
            address: format!("localhost:{port}"),
        }
    }
}

impl Drop for Registry {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn sha256(body: &[u8]) -> String {
    format!("sha256:{}", hex(&Sha256::digest(body)))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn append(builder: &mut tar::Builder<std::fs::File>, path: &str, body: &[u8]) {
    let mut header = tar::Header::new_ustar();
    header.set_size(body.len() as u64);
    header.set_mode(0o644);
    header.set_mtime(0);
    builder.append_data(&mut header, path, body).unwrap();
}

/// Writes a one-image OCI layout archive for `goarch`, as `pint export` writes a kit's.
fn kit_archive(path: &Path, goarch: &str) {
    let layer = format!("the {goarch} kit layer").into_bytes();
    let config = serde_json::to_vec(&serde_json::json!({
        "architecture": goarch,
        "os": "linux",
        "config": {"Labels": {"io.buildsys.kit.name": KIT}},
        "rootfs": {"type": "layers", "diff_ids": [sha256(&layer)]},
    }))
    .unwrap();
    let manifest = serde_json::to_vec(&serde_json::json!({
        "schemaVersion": 2,
        "mediaType": "application/vnd.oci.image.manifest.v1+json",
        "config": {
            "mediaType": "application/vnd.oci.image.config.v1+json",
            "digest": sha256(&config),
            "size": config.len(),
        },
        "layers": [{
            "mediaType": "application/vnd.oci.image.layer.v1.tar",
            "digest": sha256(&layer),
            "size": layer.len(),
        }],
    }))
    .unwrap();
    let index = serde_json::to_vec(&serde_json::json!({
        "schemaVersion": 2,
        "mediaType": "application/vnd.oci.image.index.v1+json",
        "manifests": [{
            "mediaType": "application/vnd.oci.image.manifest.v1+json",
            "digest": sha256(&manifest),
            "size": manifest.len(),
        }],
    }))
    .unwrap();
    let mut builder = tar::Builder::new(std::fs::File::create(path).unwrap());
    append(&mut builder, "oci-layout", br#"{"imageLayoutVersion":"1.0.0"}"#);
    append(&mut builder, "index.json", &index);
    for blob in [&layer, &config, &manifest] {
        let digest = sha256(blob);
        let hex = digest.trim_start_matches("sha256:");
        append(&mut builder, &format!("blobs/sha256/{hex}"), blob);
    }
    builder.finish().unwrap();
}

fn krane(args: &[&str]) -> String {
    let output = Command::new(krane_bundle::KRANE.path())
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "krane {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_string()
}

fn run(program: &str, args: &[&str]) {
    let status = Command::new(program).args(args).status().unwrap();
    assert!(status.success(), "{program} {args:?} failed");
}

/// The index with crane's `artifactType` dropped from each descriptor.
fn without_artifact_type(index: &str) -> serde_json::Value {
    let mut index: serde_json::Value = serde_json::from_str(index).unwrap();
    for manifest in index["manifests"].as_array_mut().unwrap() {
        manifest.as_object_mut().unwrap().remove("artifactType");
    }
    index
}

#[test]
#[ignore]
fn pint_publish_kit_matches_publish_kit() {
    let registry = Registry::start();
    let dir = tempfile::tempdir().unwrap();
    let kit_dir: PathBuf = dir.path().join(KIT);
    std::fs::create_dir_all(&kit_dir).unwrap();
    for (arch, goarch) in [("aarch64", "arm64"), ("x86_64", "amd64")] {
        kit_archive(
            &kit_dir.join(format!("{KIT}-v{VERSION}-{BUILD_ID}-{arch}.tar")),
            goarch,
        );
    }
    let infra = dir.path().join("Infra.toml");
    std::fs::write(
        &infra,
        format!("[vendor.test]\nregistry = \"{}\"\n", registry.address),
    )
    .unwrap();
    let infra = infra.to_str().unwrap();

    // What the `publish-kit` task runs.
    run(
        PUBSYS_PATH,
        &[
            "--infra-config-path",
            infra,
            "publish-kit",
            "--kit-path",
            kit_dir.to_str().unwrap(),
            "--vendor",
            "test",
            "--repo",
            "twoliter-kit",
            "--version",
            &format!("v{VERSION}"),
            "--build-id",
            BUILD_ID,
        ],
    );
    let project = crate::test_projects_dir().join("local-kit");
    run(
        PINT_PATH,
        &[
            "--project",
            project.to_str().unwrap(),
            "publish",
            "--infra-config-path",
            infra,
            "kit",
            KIT,
            "--publish-vendor",
            "test",
            "--repo",
            "pint-kit",
            "--version",
            VERSION,
            "--build-id",
            BUILD_ID,
            "--kit-path",
            kit_dir.to_str().unwrap(),
        ],
    );

    let at = |repo: &str, tag: &str| format!("{}/{repo}:{tag}", registry.address);
    for arch in ["aarch64", "x86_64"] {
        let tag = format!("v{VERSION}-{BUILD_ID}-{arch}");
        assert_eq!(
            krane(&["digest", &at("pint-kit", &tag)]),
            krane(&["digest", &at("twoliter-kit", &tag)]),
            "the {arch} manifests differ"
        );
    }
    let tag = format!("v{VERSION}");
    let twoliter = krane(&["manifest", &at("twoliter-kit", &tag)]);
    let pint = krane(&["manifest", &at("pint-kit", &tag)]);
    assert_eq!(
        without_artifact_type(&pint),
        without_artifact_type(&twoliter),
        "the indexes differ beyond crane's artifactType:\npint: {pint}\ntwoliter: {twoliter}"
    );
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&pint).unwrap(),
        without_artifact_type(&pint),
        "pint's index has an artifactType"
    );
    // The known difference; if krane stops adding it, the index digests match and the
    // comparison above can become one of digests.
    assert_ne!(
        serde_json::from_str::<serde_json::Value>(&twoliter).unwrap(),
        without_artifact_type(&twoliter),
        "crane's index no longer has an artifactType: {twoliter}"
    );
}
