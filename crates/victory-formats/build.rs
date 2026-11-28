//! Build-time guard for the BCPack format tables.
//!
//! The tables (`src/bcpack-tables.bin`) are deliberately not committed:
//! docs/asset-policy.md keeps everything but our own code out of the
//! repository, and `Initialize-FormatTables.ps1` fetches a hash-verified
//! copy instead. On a fresh clone without them, the `include_bytes!` in
//! `bcpack.rs` fails with a bare "couldn't read ... os error 2", which
//! says nothing about the fix. This script catches the same condition
//! earlier and prints the actual instructions.

use std::path::Path;

/// Bytes of the table file; mirrors `bcpack.rs`'s `TABLES_SIZE`
/// (128 models * 9 buckets * 2 B, the five rank tables, 512 u16 control
/// words, 255 dictionary entries per format).
const TABLES_SIZE: u64 = (128 * 9 * 2)
    + 256
    + 64
    + 256
    + 64
    + 64
    + (512 * 2)
    + 255 * (6 + 16 + 8 + 32 + 2 + 16 + 4 + 32 + 25 + 33 + 50 + 66);

fn main() {
    let manifest = std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR");
    let tables = Path::new(&manifest).join("src/bcpack-tables.bin");
    println!("cargo:rerun-if-changed=src/bcpack-tables.bin");
    println!("cargo:rerun-if-changed=build.rs");

    if !tables.is_file() {
        panic!(
            "\nvictory-formats is missing the BCPack format tables.\n\
             \n\
             The tables are a separate, hash-verified download; they are\n\
             not committed to git (docs/asset-policy.md). To fetch them:\n\
             \n\
             - Windows: from the checkout root run\n\
                 powershell -ExecutionPolicy Bypass -File .\\Initialize-FormatTables.ps1\n\
               (Setup.cmd runs the same script, and re-extracting a source\n\
               zip that ships with the tree also brings the file).\n\
             - macOS/Linux: the same script under PowerShell Core:\n\
                 pwsh ./Initialize-FormatTables.ps1\n\
             \n\
             Expected at: {}\n",
            tables.display()
        );
    }

    let size = std::fs::metadata(&tables)
        .unwrap_or_else(|e| panic!("cannot stat {}: {e}", tables.display()))
        .len();
    if size != TABLES_SIZE {
        panic!(
            "bcpack-tables.bin is {size} bytes, expected {TABLES_SIZE}: it is\n\
             damaged or from another build. Delete it and run\n\
             Initialize-FormatTables.ps1 to fetch a hash-verified copy."
        );
    }
}
