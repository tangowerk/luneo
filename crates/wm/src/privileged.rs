//! Privileged clients (W5): protocols that let a client act as the user (the virtual keyboard)
//! are only for luneod. A client is luneod when its process runs the `luneod` binary.
//! `LUNEO_WM_VKBD_ANY=1` opens the virtual keyboard to every client (tests with wtype).

use smithay::reexports::wayland_server::{Client, DisplayHandle};

/// Whether the client's process is luneod.
pub fn is_luneod(dh: &DisplayHandle, client: &Client) -> bool {
    let Ok(cred) = client.get_credentials(dh) else { return false };
    exe_is_luneod(cred.pid)
}

fn exe_is_luneod(pid: i32) -> bool {
    let Ok(exe) = std::fs::read_link(format!("/proc/{pid}/exe")) else { return false };
    // A rebuilt binary shows as "luneod (deleted)" until the daemon restarts.
    exe.file_name().and_then(|n| n.to_str()).is_some_and(|n| n == "luneod" || n == "luneod (deleted)")
}

/// The filter for the virtual keyboard global.
pub fn virtual_keyboard(dh: &DisplayHandle) -> impl Fn(&Client) -> bool + Send + Sync + 'static {
    let any = std::env::var_os("LUNEO_WM_VKBD_ANY").is_some_and(|v| v != "0");
    let dh = dh.clone();
    move |c| any || is_luneod(&dh, c)
}

#[cfg(test)]
mod tests {
    #[test]
    fn this_process_is_not_luneod() {
        assert!(!super::exe_is_luneod(std::process::id() as i32));
    }
}
