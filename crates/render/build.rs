//! Compiles the GLSL shaders to SPIR-V with glslc (shaderc).
use std::process::Command;

fn main() {
    let out = std::env::var("OUT_DIR").unwrap();
    for name in ["quad.vert", "quad.frag"] {
        let src = format!("shaders/{name}");
        println!("cargo:rerun-if-changed={src}");
        println!("cargo:rerun-if-changed=shaders/common.glsl");
        let status = Command::new("glslc")
            .args(["-O", "--target-env=vulkan1.3", &src, "-o", &format!("{out}/{name}.spv")])
            .status()
            .expect("glslc not found (install shaderc)");
        assert!(status.success(), "glslc failed for {src}");
    }
}
