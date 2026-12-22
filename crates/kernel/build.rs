fn main() {
    let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    println!("cargo:rustc-link-arg-bins=-T{dir}/link.ld");
    println!("cargo:rerun-if-changed=link.ld");

    // The public key that updates must be signed with. Your own: LUNEO_BEAM_UPDATE_PUB=/path/to/file.
    println!("cargo:rerun-if-env-changed=LUNEO_BEAM_UPDATE_PUB");
    let path = std::env::var("LUNEO_BEAM_UPDATE_PUB").unwrap_or(format!("{dir}/../../boot/update.pub"));
    println!("cargo:rerun-if-changed={path}");
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
    let text = text.trim();
    assert_eq!(text.len(), 64, "{path} is not a public key");
    let bytes: Vec<u8> = (0..32).map(|i| u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).unwrap()).collect();
    let out = std::env::var("OUT_DIR").unwrap();
    std::fs::write(format!("{out}/update.key"), bytes).unwrap();
}
