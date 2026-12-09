fn main() {
    // the page is compiled into the binary by `generate_context!`: a change under ui/ must
    // rebuild this crate, or the window keeps serving the previous page
    println!("cargo:rerun-if-changed=../ui");
    tauri_build::build()
}
