/*!

Prepare and package embedded tools in a tarball to be included with Twoliter.

!*/

// The performance cost of this is infinitesimal, and we get a better panic stack with `expect`.
#![allow(clippy::expect_fun_call)]

use bytes::BufMut;
use flate2::write::ZlibEncoder;
use flate2::Compression;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::time::SystemTime;
use std::{env, fs};

fn main() {
    // The scripts are compiled into the `build-scripts` build dependency, so cargo reruns this
    // script whenever they change.
    println!("cargo:rerun-if-changed=build.rs");
    let paths = Paths::new();

    let _ = fs::remove_dir_all(&paths.prep_dir);
    fs::create_dir_all(&paths.prep_dir).expect(&format!(
        "Unable to create directory '{}'",
        paths.prep_dir.display()
    ));

    // Stage exactly the declared scripts and assets, so the tarball matches
    // `build_scripts::FINGERPRINT` and never picks up untracked files.
    for script in build_scripts::all() {
        stage(&paths.prep_dir.join(script.name), script);
    }

    // Create tarball in memory.
    println!("Starting tarball creation at {:?}", SystemTime::now());
    let mut buf_writer = Vec::new().writer();
    let enc = ZlibEncoder::new(&mut buf_writer, Compression::default());
    let mut tar = tar::Builder::new(enc);
    // Zero mtimes/uids/gids and mask modes so the embedded tarball is
    // byte-identical across builds of the same source tree.
    tar.mode(tar::HeaderMode::Deterministic);
    tar.append_dir_all("", &paths.prep_dir).unwrap();

    // Drop tar object to ensure any finalizing steps are done.
    drop(tar);

    // Get a reference to the tarball bytes.
    let tar_gz_data = buf_writer.get_ref();
    println!("tar_gz is {} megabytes", tar_gz_data.len() / 1024);

    // Write the tarball to the OUT_DIR where it can be imported during the build.
    fs::write(&paths.tar_gz, tar_gz_data).expect(&format!(
        "Unable to write to file '{}'",
        paths.tar_gz.display()
    ));
    println!("Done at {:?}", SystemTime::now());
}

struct Paths {
    /// The directory that we will write everything to before creating a tarball.
    prep_dir: PathBuf,
    /// The path to tools.tar.gz
    tar_gz: PathBuf,
}

impl Paths {
    fn new() -> Self {
        // This is the directory that cargo creates for us so that we can pass things from the build
        // script to the main compilation phase.
        let out_dir =
            PathBuf::from(env::var("OUT_DIR").expect("The cargo variable 'OUT_DIR' is missing"));

        Self {
            prep_dir: out_dir.join("tools"),
            tar_gz: out_dir.join("tools.tar.gz"),
        }
    }
}

/// Write `script` to `dest` with its declared mode, creating parent directories as needed.
fn stage(dest: &std::path::Path, script: &build_scripts::Script) {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).expect(&format!(
            "Unable to create destination directory '{}'",
            parent.display()
        ));
    }
    fs::write(dest, script.body).expect(&format!("Unable to write '{}'", dest.display()));
    fs::set_permissions(dest, fs::Permissions::from_mode(script.mode)).expect(&format!(
        "Unable to set permissions on '{}'",
        dest.display()
    ));
}
