//! Emits `TOOLS_FINGERPRINT`; see `src/fingerprint.rs`.

// The performance cost of this is infinitesimal, and we get a better panic stack with `expect`.
#![allow(clippy::expect_fun_call)]

#[allow(dead_code)]
#[path = "src/fingerprint.rs"]
mod fingerprint;

use std::path::PathBuf;
use std::{env, fs};

fn main() {
    let manifest_dir = PathBuf::from(
        env::var("CARGO_MANIFEST_DIR").expect("The cargo variable 'CARGO_MANIFEST_DIR' is missing"),
    );
    let out_dir =
        PathBuf::from(env::var("OUT_DIR").expect("The cargo variable 'OUT_DIR' is missing"));
    let root = manifest_dir
        .parent()
        .expect("pint is not inside the workspace")
        .to_path_buf();

    println!("cargo:rerun-if-changed=src/fingerprint.rs");
    let fp = fingerprint::compute(
        &root.join("tools"),
        &root.join("Cargo.lock"),
        &root.join("Cargo.toml"),
        build_scripts::FINGERPRINT,
        fingerprint::TOOL_CRATES,
    )
    .expect("Unable to compute TOOLS_FINGERPRINT");
    for path in &fp.watched {
        println!("cargo:rerun-if-changed={}", path.display());
    }

    let dest = out_dir.join("tools_fingerprint.rs");
    fs::write(
        &dest,
        format!(
            "/// sha256 over the scripts and tool crates that run inside build containers.\n\
             pub const TOOLS_FINGERPRINT: &str = \"{}\";\n",
            fp.digest
        ),
    )
    .expect(&format!("Unable to write '{}'", dest.display()));
}
