//! Gives the build an identity: `TM_BUILD_ID`, 32 hexadecimal digits from
//! the source code of every crate a run is built from, the workspace
//! manifest, and the lock file. `tm_run::BUILD_ID` puts it in the run key
//! and in `run.json`, so resume refuses a run folder another build began.
//!
//! The digits are two 64-bit FNV-1a sums over each file's path and bytes,
//! with carriage returns left out so a checkout with Windows line endings
//! gets the same identity. It tells builds apart; it is not a security
//! checksum.

use std::path::{Path, PathBuf};

/// The model calls tm-check during network construction as well as when
/// reporting results. Its HPMS matches size boundary stations and count
/// ramps. Only the parity harness is absent from every production run.
const NOT_LINKED: [&str; 1] = ["tm-parity"];

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let rd = std::fs::read_dir(dir).unwrap_or_else(|e| panic!("reading {}: {e}", dir.display()));
    for e in rd {
        let p = e.expect("reading a model source entry").path();
        if p.is_dir() {
            walk(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

fn fnv(mut h: u64, bytes: impl Iterator<Item = u8>) -> u64 {
    for b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

fn main() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("set by cargo"));
    let root = manifest.join("..").join("..");
    let crates = root.join("crates");
    let mut files = vec![
        root.join("Cargo.toml"),
        root.join("Cargo.lock"),
        root.join("crates/tm-run/build.rs"),
    ];
    // The desktop uses its own Cargo workspace and may resolve a different
    // patch release of a model dependency. Invalidate both entry points
    // after a lock change. Standalone engine checkouts can omit the app.
    let desktop = root.join("apps/desktop/src-tauri/Cargo.lock");
    if desktop.try_exists().expect("checking desktop lock file") {
        println!("cargo:rerun-if-changed={}", desktop.display());
        files.push(desktop);
    }
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(&crates)
        .expect("reading workspace crates")
        .map(|e| e.expect("reading crate entry").path())
        .collect();
    dirs.sort();
    for d in dirs {
        let name = d
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if !d.join("Cargo.toml").is_file() || NOT_LINKED.contains(&name.as_str()) {
            continue;
        }
        files.push(d.join("Cargo.toml"));
        walk(&d.join("src"), &mut files);
        println!("cargo:rerun-if-changed={}", d.join("Cargo.toml").display());
        println!("cargo:rerun-if-changed={}", d.join("src").display());
    }
    println!(
        "cargo:rerun-if-changed={}",
        root.join("Cargo.toml").display()
    );
    println!(
        "cargo:rerun-if-changed={}",
        root.join("Cargo.lock").display()
    );
    println!("cargo:rerun-if-changed=build.rs");

    // Paths relative to the workspace, with forward slashes, in sorted order.
    let mut named: Vec<(String, PathBuf)> = files
        .into_iter()
        .map(|p| {
            let rel = p
                .strip_prefix(&root)
                .unwrap_or(&p)
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            (rel, p)
        })
        .collect();
    named.sort();
    // Two sums from different starting values: 128 bits.
    let (mut a, mut b) = (0xcbf2_9ce4_8422_2325u64, 0x6c62_272e_07bb_0142u64);
    for (rel, path) in &named {
        let bytes =
            std::fs::read(path).unwrap_or_else(|e| panic!("reading {}: {e}", path.display()));
        for h in [&mut a, &mut b] {
            *h = fnv(*h, rel.bytes());
            *h = fnv(*h, [0u8].into_iter());
            *h = fnv(*h, bytes.iter().copied().filter(|c| *c != b'\r'));
            *h = fnv(*h, [0xffu8].into_iter());
        }
    }
    println!("cargo:rustc-env=TM_BUILD_ID={a:016x}{b:016x}");
}
