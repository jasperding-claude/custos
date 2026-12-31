fn main() {
    let dist = std::path::Path::new("../../web/dist");
    if let Err(error) = std::fs::create_dir_all(dist) {
        println!("cargo::error=cannot create web/dist: {error}");
    }
    println!("cargo::rerun-if-changed=../../web/dist");
    tauri_build::build()
}
