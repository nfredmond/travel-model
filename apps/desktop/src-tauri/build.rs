//! Build script: embed the parity ledger and the front end's third-party
//! license notices, then run Tauri's build step.
//!
//! The ledger is `docs/parity-ledger.md` at the repository root, written by
//! `cargo run -p tm-parity --bin parity-report`. When the file is missing, an
//! empty ledger is embedded and the window says no comparisons are recorded.
//! Nothing is ever substituted for missing ledger content.
//!
//! `TM_PARITY_LEDGER`, if set, names a different ledger file to embed. It
//! exists to test the window's table rendering; a file it names must exist.

use std::path::{Path, PathBuf};

fn main() {
    println!("cargo:rerun-if-env-changed=TM_PARITY_LEDGER");
    let text = match std::env::var_os("TM_PARITY_LEDGER") {
        Some(path) => {
            let path = PathBuf::from(path);
            println!("cargo:rerun-if-changed={}", path.display());
            std::fs::read_to_string(&path).unwrap_or_else(|e| {
                panic!(
                    "TM_PARITY_LEDGER names {}, which cannot be read: {e}",
                    path.display()
                )
            })
        }
        None => {
            let manifest_dir = PathBuf::from(
                std::env::var("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR"),
            );
            let ledger = manifest_dir.join("../../../docs/parity-ledger.md");
            // Rebuild when the ledger appears, changes, or disappears.
            println!("cargo:rerun-if-changed={}", ledger.display());
            std::fs::read_to_string(&ledger).unwrap_or_default()
        }
    };
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("cargo sets OUT_DIR"));
    write_if_changed(&out_dir.join("parity-ledger.md"), &text);

    // Front-end license notices, written by
    // `apps/desktop/scripts/third-party-notices.mjs` (`pnpm notices`). When the
    // file is missing, an empty string is embedded, as for the ledger.
    let manifest_dir =
        PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR"));
    let notices = manifest_dir.join("../../../licenses/MapLibre-GL-JS-and-npm-dependencies.txt");
    // Rebuild when the notices file appears, changes, or disappears.
    println!("cargo:rerun-if-changed={}", notices.display());
    let notices_text = std::fs::read_to_string(&notices).unwrap_or_default();
    write_if_changed(&out_dir.join("third-party-notices.txt"), &notices_text);

    tauri_build::build();
}

fn write_if_changed(path: &Path, text: &str) {
    if std::fs::read_to_string(path).ok().as_deref() != Some(text) {
        std::fs::write(path, text)
            .unwrap_or_else(|e| panic!("cannot write {}: {e}", path.display()));
    }
}
