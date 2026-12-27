fn main() {
    println!("cargo:rerun-if-changed=assets/app.ico");
    println!("cargo:rerun-if-changed=app.rc");

    #[cfg(target_os = "windows")]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        // Compile app.rc (ICON resource #1 + VERSIONINFO) for both MSVC (rc.exe)
        // and GNU (windres) toolchains so hyperdrop.exe, Explorer shortcuts, and
        // Win32 LoadImageW(MAKEINTRESOURCEW(1)) always receive the brand icon.
        embed_resource::compile("app.rc", embed_resource::NONE)
            .manifest_required()
            .expect("failed to compile Windows icon resource (app.rc)");
    }
}
