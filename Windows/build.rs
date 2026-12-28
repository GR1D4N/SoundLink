fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    // Only embed Windows resources when actually building on a Windows host;
    // cross-checking the target from another OS has no rc.exe.
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let host = std::env::var("HOST").unwrap_or_default();
    if target_os == "windows" && host.contains("windows") {
        let mut res = winres::WindowsResource::new();
        res.set_icon("assets/icon.ico");
        res.set("ProductName", "SoundLink");
        res.set("FileDescription", "SoundLink");
        res.set("LegalCopyright", "SoundLink");
        match res.compile() {
            Ok(()) => {}
            Err(e) => panic!("failed to embed Windows resources: {e}"),
        }
    }
}
