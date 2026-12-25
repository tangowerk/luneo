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
/// it (luneo-wm's own frame then waits for it); without one and finished.
static COMMITS: [AtomicU32; 3] = [const { AtomicU32::new(0) }; 3];

pub fn take_commits() -> [u32; 3] {
    std::array::from_fn(|i| COMMITS[i].swap(0, Ordering::Relaxed))
}

fn count(explicit: bool, buffer: &smithay::backend::allocator::dmabuf::Dmabuf) {
    let kind = if explicit { 0 } else if buffer.generate_blocker(Interest::READ).is_ok() { 1 } else { 2 };
    COMMITS[kind].fetch_add(1, Ordering::Relaxed);
}

/// A new surface: a commit with a dmabuf and an acquire point waits until the point is reached.
pub fn new_surface(surface: &WlSurface) {
    compositor::add_pre_commit_hook::<Wm, _>(surface, |wm, _dh, surface| {
        if wm.syncobj.is_none() {
            return;
        }
        let point = with_states(surface, |states| {
            let point = states.cached_state.get::<DrmSyncobjCachedState>().pending().acquire_point.clone();
            let dmabuf = match states.cached_state.get::<SurfaceAttributes>().pending().buffer.as_ref() {
                Some(BufferAssignment::NewBuffer(b)) => smithay::wayland::dmabuf::get_dmabuf(b).ok().cloned(),
                _ => None,
            };
            if let Some(b) = dmabuf.as_ref().filter(|_| crate::udev::stats_log()) {
                count(point.is_some(), b);
            }
            point.filter(|_| dmabuf.is_some())
        });
        let Some(point) = point else { return };
        let Some(client) = surface.client() else { return };
        let (blocker, source) = match point.generate_blocker() {
            Ok(b) => b,
            Err(e) => {
                eprintln!("luneo-wm: syncobj blocker: {e}");
                return;
            }
        };
        let added = wm.handle.insert_source(source, move |_, _, wm| {
            let dh = wm.dh.clone();
            wm.client_compositor_state(&client).blocker_cleared(wm, &dh);
            Ok(())
        });
        if added.is_ok() {
            compositor::add_blocker(surface, blocker);
        }
    });
}
