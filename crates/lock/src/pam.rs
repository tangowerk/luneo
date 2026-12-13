//! Password check through PAM (service `luneo`, see pam/luneo).
//!
//! One `pam_start` … `pam_end` transaction per attempt, run on a worker thread so the lock
//! screen keeps drawing. The password lives in a [`Secret`] that is wiped on drop; the copy
//! handed to PAM is malloc'd as PAM requires and freed (after wiping) by PAM itself.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::ptr;

/// The PAM service file luneo-lock authenticates against.
pub const SERVICE: &str = "luneo";
pub const SERVICE_FILE: &str = "/etc/pam.d/luneo";

const PAM_SUCCESS: c_int = 0;
const PAM_BUF_ERR: c_int = 5;
const PAM_CONV_ERR: c_int = 19;
const PAM_PROMPT_ECHO_OFF: c_int = 1;
const PAM_PROMPT_ECHO_ON: c_int = 2;
const PAM_ERROR_MSG: c_int = 3;
const PAM_TEXT_INFO: c_int = 4;

#[repr(C)]
struct PamMessage {
    msg_style: c_int,
    msg: *const c_char,
}

#[repr(C)]
struct PamResponse {
    resp: *mut c_char,
    resp_retcode: c_int,
}

type ConvFn = unsafe extern "C" fn(c_int, *mut *const PamMessage, *mut *mut PamResponse, *mut c_void) -> c_int;

#[repr(C)]
struct PamConv {
    conv: ConvFn,
    appdata_ptr: *mut c_void,
}

#[link(name = "pam")]
unsafe extern "C" {
    fn pam_start(service: *const c_char, user: *const c_char, conv: *const PamConv, pamh: *mut *mut c_void) -> c_int;
    fn pam_authenticate(pamh: *mut c_void, flags: c_int) -> c_int;
    fn pam_end(pamh: *mut c_void, status: c_int) -> c_int;
    fn pam_strerror(pamh: *mut c_void, errnum: c_int) -> *const c_char;
}

/// Bytes that are overwritten with zeros when dropped.
pub struct Secret(Vec<u8>);

impl Secret {
    pub fn new() -> Secret {
        // Fixed capacity: pushing never reallocates (a reallocation would leave a copy behind).
        let v: Vec<u8> = Vec::with_capacity(MAX_LEN + 4);
        // Locked into RAM: the password never goes to swap (B-055). 1 KB, far below
        // RLIMIT_MEMLOCK; a failure (limit 0) leaves it unlocked but still wiped.
        // SAFETY: the range is our own allocation.
        unsafe { libc::mlock(v.as_ptr() as *const c_void, v.capacity()) };
        Secret(v)
    }

    pub fn push_str(&mut self, s: &str) {
        if self.0.len() + s.len() <= MAX_LEN {
            self.0.extend_from_slice(s.as_bytes());
        }
    }

    /// Removes the last character.
    pub fn pop(&mut self) {
        while let Some(b) = self.0.pop() {
            // SAFETY: volatile write into our own buffer.
            unsafe { ptr::write_volatile(self.0.as_mut_ptr().add(self.0.len()), 0) };
            if b & 0xC0 != 0x80 {
                break;
            }
        }
    }

    pub fn clear(&mut self) {
        wipe(&mut self.0);
        self.0.clear();
    }

    /// Characters typed (for the dots).
    pub fn chars(&self) -> usize {
        self.0.iter().filter(|b| *b & 0xC0 != 0x80).count()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The raw bytes (to hand them to the polkit helper without a copy).
    pub fn bytes(&self) -> &[u8] {
        &self.0
    }

    /// Moves the content out, leaving this empty (no copy stays behind).
    pub fn take(&mut self) -> Secret {
        std::mem::replace(self, Secret::new())
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        wipe(&mut self.0);
        // SAFETY: the range locked in `new`.
        unsafe { libc::munlock(self.0.as_ptr() as *const c_void, self.0.capacity()) };
    }
}

/// Overwrites a string's bytes (typed key text) before it is freed.
pub fn wipe_string(s: String) {
    let mut v = s.into_bytes();
    wipe(&mut v);
}

/// Longest password accepted (bytes).
pub const MAX_LEN: usize = 1024;

fn wipe(v: &mut Vec<u8>) {
    let cap = v.capacity();
    let p = v.as_mut_ptr();
    for i in 0..cap {
        // SAFETY: within the allocation; volatile so the compiler keeps the writes.
        unsafe { ptr::write_volatile(p.add(i), 0) };
    }
}

/// Result of one attempt.
#[derive(Debug)]
pub struct Outcome {
    pub ok: bool,
    /// Messages PAM showed (faillock wait, errors), in order.
    pub messages: Vec<String>,
}

struct ConvData<'a> {
    password: &'a Secret,
    messages: Vec<String>,
}

unsafe extern "C" fn conv(n: c_int, msg: *mut *const PamMessage, resp: *mut *mut PamResponse, data: *mut c_void) -> c_int {
    if n <= 0 || n > 32 || msg.is_null() || resp.is_null() || data.is_null() {
        return PAM_CONV_ERR;
    }
    // SAFETY: PAM passes `n` messages and our ConvData; the response array is ours to allocate
    // with calloc (PAM frees it and each `resp` string).
    unsafe {
        let d = &mut *(data as *mut ConvData);
        let out = libc::calloc(n as usize, std::mem::size_of::<PamResponse>()) as *mut PamResponse;
        if out.is_null() {
            return PAM_BUF_ERR;
        }
        for i in 0..n as usize {
            // Linux-PAM: `msg` points to an array of pointers.
            let m = &**msg.add(i);
            let text = if m.msg.is_null() { String::new() } else { CStr::from_ptr(m.msg).to_string_lossy().into_owned() };
            match m.msg_style {
                PAM_PROMPT_ECHO_OFF => {
                    let p = libc::malloc(d.password.0.len() + 1) as *mut u8;
                    if p.is_null() {
                        free_responses(out, i);
                        return PAM_BUF_ERR;
                    }
                    ptr::copy_nonoverlapping(d.password.0.as_ptr(), p, d.password.0.len());
                    *p.add(d.password.0.len()) = 0;
                    (*out.add(i)).resp = p as *mut c_char;
                }
                // Only a password is ever asked; anything else (user name, OTP) is refused.
                PAM_PROMPT_ECHO_ON => {
                    free_responses(out, i);
                    return PAM_CONV_ERR;
                }
                PAM_ERROR_MSG | PAM_TEXT_INFO => {
                    if !text.trim().is_empty() {
                        d.messages.push(text.trim().to_string());
                    }
                }
                _ => {
                    free_responses(out, i);
                    return PAM_CONV_ERR;
                }
            }
        }
        *resp = out;
        PAM_SUCCESS
    }
}

/// Frees the first `n` responses (wiping passwords) and the array.
unsafe fn free_responses(out: *mut PamResponse, n: usize) {
    // SAFETY: called from `conv` with its own calloc'd array.
    unsafe {
        for i in 0..n {
            let r = (*out.add(i)).resp;
            if !r.is_null() {
                let len = libc::strlen(r);
                for j in 0..len {
                    ptr::write_volatile(r.add(j), 0);
                }
                libc::free(r as *mut c_void);
            }
        }
        libc::free(out as *mut c_void);
    }
}

/// Name of the user running us.
pub fn user_name() -> Option<String> {
    // SAFETY: getpwuid_r with a buffer we own.
    unsafe {
        let mut pw: libc::passwd = std::mem::zeroed();
        let mut buf = vec![0 as c_char; 4096];
        let mut res = ptr::null_mut();
        libc::getpwuid_r(libc::getuid(), &mut pw, buf.as_mut_ptr(), buf.len(), &mut res);
        if res.is_null() || pw.pw_name.is_null() {
            return None;
        }
        Some(CStr::from_ptr(pw.pw_name).to_string_lossy().into_owned())
    }
}

/// Whether luneo-lock runs inside a luneo test guest (`LUNEO_GUEST`, set by the guest scripts).
pub fn guest() -> bool {
    std::env::var_os("LUNEO_GUEST").is_some_and(|v| !v.is_empty() && v != "0")
}

/// The guest's test password instead of PAM (W6: lock tests in the wm guest never touch the
/// user's account). Only in debug builds and only in a guest: a release luneo-lock does not even
/// contain the variable's name (checked by `scripts/check-lock-release.sh`).
#[cfg(debug_assertions)]
pub fn fake_password() -> Option<String> {
    if !guest() {
        return None;
    }
    std::env::var("LUNEO_LOCK_FAKE_PASSWORD").ok().filter(|p| !p.is_empty())
}

#[cfg(not(debug_assertions))]
pub fn fake_password() -> Option<String> {
    None
}

/// Runs one authentication (blocking: PAM may sleep after a failure).
pub fn authenticate(user: &str, password: &Secret) -> Outcome {
    if let Some(fake) = fake_password() {
        let ok = password.0 == fake.as_bytes();
        if !ok {
            std::thread::sleep(std::time::Duration::from_millis(300));
        }
        return Outcome { ok, messages: Vec::new() };
    }
    let (Ok(service), Ok(user)) = (CString::new(SERVICE), CString::new(user)) else {
        return Outcome { ok: false, messages: vec!["invalid user name".into()] };
    };
    let mut data = ConvData { password, messages: Vec::new() };
    let conv = PamConv { conv, appdata_ptr: &mut data as *mut ConvData as *mut c_void };
    let mut h: *mut c_void = ptr::null_mut();
    // SAFETY: valid C strings and conversation struct that outlive the transaction.
    let rc = unsafe { pam_start(service.as_ptr(), user.as_ptr(), &conv, &mut h) };
    if rc != PAM_SUCCESS || h.is_null() {
        return Outcome { ok: false, messages: vec![format!("PAM start failed ({rc})")] };
    }
    // SAFETY: `h` is a live handle until pam_end.
    let rc = unsafe { pam_authenticate(h, 0) };
    let ok = rc == PAM_SUCCESS;
    if !ok && data.messages.is_empty() {
        // SAFETY: pam_strerror returns a static string.
        let e = unsafe { pam_strerror(h, rc) };
        if !e.is_null() && rc != 7 {
            // 7 = PAM_AUTH_ERR: shown as "Wrong password" by the caller.
            data.messages.push(unsafe { CStr::from_ptr(e) }.to_string_lossy().into_owned());
        }
    }
    // SAFETY: ends the transaction started above.
    unsafe { pam_end(h, rc) };
    Outcome { ok, messages: std::mem::take(&mut data.messages) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_edits_by_character() {
        let mut s = Secret::new();
        s.push_str("aä€");
        assert_eq!(s.chars(), 3);
        s.pop();
        assert_eq!(s.chars(), 2);
        assert_eq!(s.0, "aä".as_bytes());
        s.pop();
        s.pop();
        assert!(s.is_empty());
        s.pop();
        assert!(s.is_empty());
    }

    #[test]
    fn key_text_is_wiped() {
        let mut v = String::from("abc").into_bytes();
        wipe(&mut v);
        assert_eq!(v, [0, 0, 0]);
        wipe_string(String::from("geheim"));
    }

    #[test]
    fn secret_is_locked_in_ram() {
        let locked = || {
            std::fs::read_to_string("/proc/self/status")
                .ok()
                .and_then(|t| t.lines().find(|l| l.starts_with("VmLck:")).and_then(|l| l.split_whitespace().nth(1)?.parse::<u64>().ok()))
                .unwrap_or(0)
        };
        let s = Secret::new();
        assert!(locked() > 0, "mlock failed (RLIMIT_MEMLOCK 0?)");
        drop(s);
    }

    #[test]
    fn secret_take_and_limit() {
        let mut s = Secret::new();
        s.push_str(&"x".repeat(MAX_LEN));
        s.push_str("y");
        assert_eq!(s.chars(), MAX_LEN);
        let cap = s.0.capacity();
        let t = s.take();
        assert!(s.is_empty());
        assert_eq!(t.chars(), MAX_LEN);
        assert_eq!(t.0.capacity(), cap, "no reallocation");
    }
}
