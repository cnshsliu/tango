//! Unlink `tango-tui` before rustc links it.
//!
//! On macOS, `ld -o tango-tui` overwrites the Mach-O in place. If tango is
//! running from that vnode, AMFI invalidates the signature: the process is
//! SIGKILL'd (`killed`) and every later exec of that path dies the same way
//! (crash report: "Code Signature Invalid") until the file is replaced or
//! `codesign --force -s -` rewrites it. Removing the path first makes ld
//! create a new inode; the running process keeps the old (deleted) one.
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    // a missing path makes this script run on every build, including a
    // dependency-only relink that would otherwise skip it
    println!("cargo:rerun-if-changed=NONEXISTENT_FORCE_UNLINK");
    if std::env::var("CARGO_CFG_TARGET_OS").ok().as_deref() != Some("macos") {
        return;
    }
    let manifest = std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let profile = std::env::var("PROFILE").unwrap_or_else(|_| "debug".into());
    let target = std::env::var("TARGET").unwrap_or_default();
    let host = std::env::var("HOST").unwrap_or_default();
    let mut dir = manifest.join("target");
    if !target.is_empty() && target != host {
        dir.push(&target);
    }
    dir.push(&profile);
    let bin = dir.join("tango-tui");
    if bin.exists() {
        let _ = std::fs::remove_file(&bin);
    }
}
