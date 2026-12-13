fn main() {
    // Windows: put the app icon inside the exe files (needs the Windows SDK's rc.exe, which Rust's MSVC setup has).
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_resource::compile("app.rc", embed_resource::NONE).manifest_optional().unwrap();
    }
    println!("cargo:rerun-if-changed=web/icons/app.ico");
}
