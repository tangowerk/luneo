//! linux-drm-syncobj-v1 (explicit sync) on DRM: a client's buffer counts once the GPU reached
//! its acquire point; the release point is signalled when luneo-wm drops its last reference to
//! the buffer (Smithay). Offered only when the device supports syncobj eventfds; nested (winit)
//! clients keep implicit sync. `LUNEO_WM_NO_SYNCOBJ=1` leaves it off (W8 probe: luneod fell back
//! to implicit sync and waited for its frames on the CPU).

use std::sync::atomic::{AtomicU32, Ordering};

use smithay::backend::drm::DrmDeviceFd;
use smithay::delegate_drm_syncobj;
use smithay::reexports::calloop::Interest;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::wayland::compositor::{self, BufferAssignment, CompositorHandler, SurfaceAttributes, with_states};
use smithay::wayland::drm_syncobj::{DrmSyncobjCachedState, DrmSyncobjHandler, DrmSyncobjState, supports_syncobj_eventfd};

use crate::state::Wm;

impl DrmSyncobjHandler for Wm {
    fn drm_syncobj_state(&mut self) -> Option<&mut DrmSyncobjState> {
        self.syncobj.as_mut()
    }
}
delegate_drm_syncobj!(Wm);

/// The GPU came up: offer explicit sync if it can wait on syncobjs (once; the first GPU's).
pub fn init(wm: &mut Wm, device: &DrmDeviceFd) {
    if wm.syncobj.is_some() || std::env::var_os("LUNEO_WM_NO_SYNCOBJ").is_some_and(|v| v == "1") {
        return;
    }
    if !supports_syncobj_eventfd(device) {
        eprintln!("luneo-wm: no drm syncobj eventfd on this device: clients use implicit sync");
        return;
    }
    wm.syncobj = Some(DrmSyncobjState::new::<Wm>(&wm.dh, device.clone()));
}

/// Commits with a dmabuf since the last look (LUNEO_WM_STATS): with an acquire point; without one and the GPU still draws
/// it (taken once it is done); without one and finished.
static COMMITS: [AtomicU32; 3] = [const { AtomicU32::new(0) }; 3];

pub fn take_commits() -> [u32; 3] {
    std::array::from_fn(|i| COMMITS[i].swap(0, Ordering::Relaxed))
}

fn count(kind: usize) {
    if crate::udev::stats_log() {
        COMMITS[kind].fetch_add(1, Ordering::Relaxed);
    }
}

/// `LUNEO_WM_NO_FENCE_WAIT=1`: take unfinished pictures at once, as before 2026-12-25 (to compare).
fn waits_for_fences() -> bool {
    static ON: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| std::env::var_os("LUNEO_WM_NO_FENCE_WAIT").is_none_or(|v| v != "1"));
    *ON
}

/// A new surface: a commit with a dmabuf counts once the GPU has finished the picture: at its acquire point, or
/// without one (Xwayland, most programs) when the buffer's own fences are done. Taken earlier, luneo-wm's frame would
/// wait for the program's drawing on the GPU, and the pointer with it.
pub fn new_surface(surface: &WlSurface) {
    compositor::add_pre_commit_hook::<Wm, _>(surface, |wm, _dh, surface| {
        let (point, dmabuf) = with_states(surface, |states| {
            let dmabuf = match states.cached_state.get::<SurfaceAttributes>().pending().buffer.as_ref() {
                Some(BufferAssignment::NewBuffer(b)) => smithay::wayland::dmabuf::get_dmabuf(b).ok().cloned(),
                _ => None,
            };
            let point = wm.syncobj.as_ref().and_then(|_| {
                states.cached_state.get::<DrmSyncobjCachedState>().pending().acquire_point.clone()
            });
            (point, dmabuf)
        });
        let Some(dmabuf) = dmabuf else { return };
        let Some(client) = surface.client() else { return };
        let cleared = move |wm: &mut Wm| {
            let dh = wm.dh.clone();
            wm.client_compositor_state(&client).blocker_cleared(wm, &dh);
        };
        if let Some(point) = point {
            count(0);
            let (blocker, source) = match point.generate_blocker() {
                Ok(b) => b,
                Err(e) => {
                    eprintln!("luneo-wm: syncobj blocker: {e}");
                    return;
                }
            };
            let added = wm.handle.insert_source(source, move |_, _, wm| {
                cleared(wm);
                Ok(())
            });
            if added.is_ok() {
                compositor::add_blocker(surface, blocker);
            }
            return;
        }
        // An error means: nothing to wait for (finished, or no fences to ask).
        let Ok((blocker, source)) = dmabuf.generate_blocker(Interest::READ) else {
            count(2);
            return;
        };
        count(1);
        if !waits_for_fences() {
            return;
        }
        let added = wm.handle.insert_source(source, move |_, _, wm| {
            cleared(wm);
            Ok(())
        });
        if added.is_ok() {
            compositor::add_blocker(surface, blocker);
        }
    });
}
