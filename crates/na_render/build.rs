//! Links NVIDIA's NGX library where the DLSS SDK is on the machine
//! (`DLSS_SDK`, the folder with its `include` and `lib`), and says so to the
//! code (`cfg(ngx)`): see `src/upscale.rs`. Without the SDK the renderer is
//! built without DLSS. (AMD's FSR needs nothing at build time: its DLLs are
//! loaded while the game runs; `FFX_SDK`, if set, is one more place they are
//! looked for.)

use std::path::Path;

fn main() {
    println!("cargo:rerun-if-env-changed=DLSS_SDK");
    println!("cargo:rerun-if-env-changed=FFX_SDK");
    println!("cargo:rustc-check-cfg=cfg(ngx)");
    let Ok(sdk) = std::env::var("DLSS_SDK") else { return };
    let libraries = Path::new(&sdk).join("lib").join("Windows_x86_64").join("x64");
    // The one built against the DLL C runtime, as Rust's own code is.
    if libraries.join("nvsdk_ngx_d.lib").exists() {
        println!("cargo:rustc-link-search=native={}", libraries.display());
        println!("cargo:rustc-link-lib=static=nvsdk_ngx_d");
        println!("cargo:rustc-cfg=ngx");
    }
}
