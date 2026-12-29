fn main() {
    // Tauri 在编译期嵌入前端，目录不存在会报错。未构建前端时嵌入空目录，
    // 使 workspace 的编译和测试不依赖 Node。正式构建由 scripts/build-app.sh 先生成前端。
    let dist = std::path::Path::new("../../web/dist");
    if let Err(error) = std::fs::create_dir_all(dist) {
        println!("cargo::error=cannot create web/dist: {error}");
    }
    println!("cargo::rerun-if-changed=../../web/dist");
    tauri_build::build()
}
