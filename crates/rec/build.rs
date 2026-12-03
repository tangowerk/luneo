//! Compiles the conversion shader to SPIR-V with glslc (shaderc) and links libopus.
use std::process::Command;

fn main() {
    let out = std::env::var("OUT_DIR").unwrap();
    for name in ["convert.comp"] {
        let src = format!("shaders/{name}");
        println!("cargo:rerun-if-changed={src}");
        let status = Command::new("glslc")
            .args(["-O", "--target-env=vulkan1.3", &src, "-o", &format!("{out}/{name}.spv")])
            .status()
            .expect("glslc not found (install shaderc)");
        assert!(status.success(), "glslc failed for {src}");
    }
    println!("cargo:rustc-link-lib=opus");
}
