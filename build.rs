fn main() {
    println!("cargo:rerun-if-changed=assets/displaystretch.exe.manifest");
    println!("cargo:rerun-if-changed=assets/displaystretch.ico");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let mut resource = winresource::WindowsResource::new();
    resource.set_manifest_file("assets/displaystretch.exe.manifest");
    resource.set("ProductName", "DisplayStretch");
    resource.set(
        "FileDescription",
        "DisplayStretch - LED geometry pre-compensation",
    );
    resource.set("CompanyName", "DisplayStretch");
    resource.set("OriginalFilename", "displaystretch.exe");
    resource.set("LegalCopyright", "MIT License");
    resource.set("FileVersion", concat!(env!("CARGO_PKG_VERSION"), ".0"));
    resource.set("ProductVersion", env!("CARGO_PKG_VERSION"));
    if std::path::Path::new("assets/displaystretch.ico").exists() {
        resource.set_icon("assets/displaystretch.ico");
    }
    if let Err(error) = resource.compile() {
        println!("cargo:warning=Windows resource compilation skipped or failed: {error}");
    }
}
