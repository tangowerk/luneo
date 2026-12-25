//! `luneo-games probe CORE FILE`: loads a game into a libretro core without playing it and prints what its board draws.

use std::ffi::{CStr, CString, c_char, c_int, c_uint, c_void};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};

use crate::arcade::Board;
use crate::retroarch;

// The part of libretro.h that loading a game needs.

#[repr(C)]
#[derive(Default)]
struct AvInfo {
    base: [c_uint; 2],
    max: [c_uint; 2],
    aspect: f32,
    fps: f64,
    rate: f64,
}

#[repr(C)]
struct GameInfo {
    path: *const c_char,
    data: *const c_void,
    size: usize,
    meta: *const c_char,
}

static SYSTEM: OnceLock<CString> = OnceLock::new();
static TURNED: AtomicU32 = AtomicU32::new(0);

unsafe extern "C" fn environment(what: c_uint, data: *mut c_void) -> bool {
    // SAFETY: the types libretro.h gives for these questions; the string lives as long as the process.
    unsafe {
        match what & 0xffff {
            // SET_ROTATION, in quarter turns.
            1 => TURNED.store(*data.cast::<c_uint>(), Ordering::Relaxed),
            // GET_SYSTEM_DIRECTORY and GET_SAVE_DIRECTORY.
            9 | 31 => *data.cast::<*const c_char>() = SYSTEM.get().map_or(std::ptr::null(), |s| s.as_ptr()),
            // SET_PIXEL_FORMAT
            10 => {}
            // GET_VARIABLE_UPDATE
            17 => *data.cast::<bool>() = false,
            _ => return false,
        }
    }
    true
}

extern "C" fn picture(_: *const c_void, _: c_uint, _: c_uint, _: usize) {}
extern "C" fn sample(_: i16, _: i16) {}
extern "C" fn samples(_: *const i16, n: usize) -> usize {
    n
}
extern "C" fn poll() {}
extern "C" fn button(_: c_uint, _: c_uint, _: c_uint, _: c_uint) -> i16 {
    0
}

fn ask(core: &Path, file: &Path) -> Result<Board, String> {
    let c = |p: &Path| CString::new(p.as_os_str().as_bytes()).map_err(|e| e.to_string());
    let _ = SYSTEM.set(c(&retroarch::home().join("system"))?);
    let (core, file) = (c(core)?, c(file)?);
    let mut av = AvInfo::default();
    // SAFETY: the functions and types of libretro.h, called in the order it asks for; the callbacks are functions of this file.
    unsafe {
        let lib = libc::dlopen(core.as_ptr(), libc::RTLD_NOW);
        if lib.is_null() {
            return Err(CStr::from_ptr(libc::dlerror()).to_string_lossy().into_owned());
        }
        let find = |name: &CStr| Some(libc::dlsym(lib, name.as_ptr())).filter(|p| !p.is_null()).ok_or("this core isn't one of libretro's");
        type Set = unsafe extern "C" fn(*const c_void);
        for (name, f) in [
            (c"retro_set_environment", environment as *const c_void),
            (c"retro_set_video_refresh", picture as *const c_void),
            (c"retro_set_audio_sample", sample as *const c_void),
            (c"retro_set_audio_sample_batch", samples as *const c_void),
            (c"retro_set_input_poll", poll as *const c_void),
            (c"retro_set_input_state", button as *const c_void),
        ] {
            std::mem::transmute::<*mut c_void, Set>(find(name)?)(f);
        }
        std::mem::transmute::<*mut c_void, unsafe extern "C" fn()>(find(c"retro_init")?)();
        let load = std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*const GameInfo) -> bool>(find(c"retro_load_game")?);
        if !load(&GameInfo { path: file.as_ptr(), data: std::ptr::null(), size: 0, meta: std::ptr::null() }) {
            return Err("the emulator refuses it.".into());
        }
        std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut AvInfo)>(find(c"retro_get_system_av_info")?)(&mut av);
    }
    let size = av.base.map(|n| u16::try_from(n).unwrap_or(0));
    if size.contains(&0) || !(10.0..=200.0).contains(&av.fps) {
        return Err("the emulator says nothing about its picture.".into());
    }
    Ok(Board { size, hz: (av.fps * 1000.0).round() / 1000.0, upright: TURNED.load(Ordering::Relaxed) % 2 == 1 })
}

/// Ends the process without the core's own clean-up, which has nothing to save.
pub fn run(mut args: impl Iterator<Item = String>) -> Result<(), String> {
    let (core, file) = args.next().zip(args.next()).ok_or("probe CORE FILE")?;
    let r = ask(&PathBuf::from(core), &PathBuf::from(file));
    println!("probe: {}", serde_json::to_string(&r).map_err(|e| e.to_string())?);
    // SAFETY: nothing of ours is open; println has written its line.
    unsafe { libc::_exit(c_int::from(r.is_err())) }
}
