use std::path::PathBuf;

fn main() {
    // the page is compiled into the binary by `generate_context!`: a change under ui/ must
    // rebuild this crate, or the window keeps serving the previous page
    println!("cargo:rerun-if-changed=../ui");

    // The bundle carries the tango binary as its sidecar, and tauri-build insists the file
    // `<externalBin>-<target triple>` exists before it compiles. Keep it current: copy the
    // repository's build of `tango-tui` in, so `cargo build`, `cargo test` and `tauri build`
    // all find one. `desktop/package-macos.sh` refreshes it for a release.
    let here = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let target = std::env::var("TARGET").expect("TARGET");
    let profile = std::env::var("PROFILE").unwrap_or_else(|_| "debug".into());
    // tui/ is a workspace of its own, so its binary lands under tui/target/; the repository's
    // target/ is where a `tango` release build or a copy from the installer would be
    // Windows binaries carry `.exe`; tauri-build names the sidecar `<externalBin>-<triple>.exe`
    let exe = if target.contains("windows") { "tango-tui.exe" } else { "tango-tui" };
    let mut src = here.join("../../tui/target").join(&profile).join(exe);
    if !src.exists() {
        src = here.join("../../target").join(&profile).join(exe);
    }
    let dst = here
        .join("binaries")
        .join(format!("tango-{target}{}", if target.contains("windows") { ".exe" } else { "" }));
    println!("cargo:rerun-if-changed={}", src.display());
    if src.exists() {
        if let Err(e) = std::fs::create_dir_all(dst.parent().expect("binaries dir")) {
            panic!("cannot make {}: {e}", dst.parent().unwrap().display());
        }
        if let Err(e) = std::fs::copy(&src, &dst) {
            panic!("cannot copy {} to {}: {e}", src.display(), dst.display());
        }
    } else if !dst.exists() {
        panic!(
            "the tango binary is missing: build it first — {} — it is the app's sidecar",
            if profile == "release" {
                "cargo build --release in tui/"
            } else {
                "cargo build in tui/"
            }
        );
    }
    tauri_build::build()
}
