fn main() {
    println!("cargo:rerun-if-changed=../assets");
    winresource::WindowsResource::new()
        .set_icon("../assets/rustpaper.ico")
        .set_manifest_file("../assets/rustpaper.manifest")
        .set("ProductName", "RustPaper")
        .set("FileDescription", "RustPaper Setup")
        .compile()
        .expect("embedding the icon");
}
