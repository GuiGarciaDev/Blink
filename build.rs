fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/blink.ico");
    // Windows "N" editions lack Media Foundation. Loading it late lets Blink start and explain that.
    println!("cargo:rustc-link-arg-bins=/DELAYLOAD:mfplat.dll");
    println!("cargo:rustc-link-arg-bins=delayimp.lib");
    // The icon and version that Windows shows for Blink.exe and its shortcuts.
    let mut about = winresource::WindowsResource::new();
    about.set_icon("src/blink.ico").set("ProductName", "Blink").set("FileDescription", "Blink");
    about.compile().expect("couldn't add the icon");
}
