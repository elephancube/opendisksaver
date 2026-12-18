fn main() {
    // The icon is embedded in the executable (Windows resource and window icon); rebuild when
    // it changes, which tauri-build does not track on its own.
    println!("cargo:rerun-if-changed=icons");
    tauri_build::build();
}
