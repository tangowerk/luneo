/// `LUNEO_BEAM_SONG`: an XM module to play instead of the own tune, `LUNEO_BEAM_SONG_CREDIT`: what the scroller says
/// about it.
fn main() {
    println!("cargo:rustc-check-cfg=cfg(song)");
    println!("cargo:rerun-if-env-changed=LUNEO_BEAM_SONG");
    println!("cargo:rerun-if-env-changed=LUNEO_BEAM_SONG_CREDIT");
    let mut credit = "FOUR VOICES AND A BIT OF ECHO".to_string();
    if let Ok(path) = std::env::var("LUNEO_BEAM_SONG") {
        println!("cargo:rerun-if-changed={path}");
        std::fs::copy(&path, format!("{}/song.xm", std::env::var("OUT_DIR").unwrap())).unwrap_or_else(|e| panic!("{path}: {e}"));
        println!("cargo:rustc-cfg=song");
        credit = std::env::var("LUNEO_BEAM_SONG_CREDIT").unwrap_or("A TRACKER MODULE".into());
    }
    println!("cargo:rustc-env=MUSIC_CREDIT={}", credit.trim().to_uppercase());
}
