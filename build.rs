//! Windows "N" editions lack Media Foundation. Loading it late lets Blink start and explain that.
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rustc-link-arg-bins=/DELAYLOAD:mfplat.dll");
    println!("cargo:rustc-link-arg-bins=delayimp.lib");
}
