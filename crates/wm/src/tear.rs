//! Tearing (W10c): a fullscreen game that asks for it (wp_tearing_control_v1 async) gets its
//! new buffers on screen at once, with an asynchronous page flip, instead of at the next vblank.
//!
//! Smithay 0.7's DrmCompositor only flips in sync, so these flips go past it: an atomic commit
//! that sets nothing but the primary plane's FB_ID, with DRM_MODE_PAGE_FLIP_ASYNC (the kernel
//! allows no other change in an async commit). Only pure game frames go this way:
//!
//! - the last vsynced frame (the *base*) scanned the fullscreen window's buffer out on the
//!   primary plane, and the game and the config allow tearing (`[games] tearing`, window rule);
//! - every other element of the frame (pointer, background, popups) is the same as in the base
//!   (id, commit, geometry), the window's element has the same geometry and source rectangle;
//! - the new buffer is a dmabuf with the base buffer's format, modifier and size.
//!
//! Anything else is a vsynced frame through the DrmCompositor, which then becomes the new base.
//! VRR stays as it is. The async flip's page-flip event arrives as the output's vblank: the
//! DrmCompositor didn't queue anything then, so it is not told (`Head::tear.pending`).
//!
//! The DrmCompositor still thinks the base frame is on screen. The first vsynced frame after
//! async ones is therefore a full one (`reset_state`), and the last async framebuffer stays
//! alive until that frame's vblank (scanning out a removed framebuffer turns the plane off).
//! Each async framebuffer holds its client buffer, so the client doesn't reuse it while shown.
//! A refused async commit falls back to a vsynced frame; after `MAX_FAILS` refusals the window
//! gets no more async flips until it leaves fullscreen.

use smithay::backend::allocator::Buffer as _;
use smithay::backend::drm::DrmDeviceFd;
use smithay::backend::drm::gbm::{GbmFramebuffer, framebuffer_from_wayland_buffer};
use smithay::backend::allocator::gbm::GbmDevice;
use smithay::backend::renderer::element::Id;
use smithay::backend::renderer::utils::{Buffer, CommitCounter};
use smithay::reexports::drm::control::{AtomicCommitFlags, Device as _, atomic::AtomicModeReq, plane, property};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Buffer as BufCoords, Physical, Rectangle};

/// Refused async commits before a window gets no more of them.
const MAX_FAILS: u32 = 3;

/// One frame element as the comparison sees it.
#[derive(Clone, Debug, PartialEq)]
pub struct Snap {
    pub id: Id,
    pub commit: CommitCounter,
    pub geo: Rectangle<i32, Physical>,
    pub src: Rectangle<f64, BufCoords>,
}

/// The dmabuf a buffer is: format, modifier, size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BufKind {
    pub fourcc: u32,
    pub modifier: u64,
    pub w: i32,
    pub h: i32,
}

/// What the last vsynced scanout frame showed.
struct Base {
    fs: Id,
    elements: Vec<Snap>,
    buf: BufKind,
    /// Game and config allow tearing (decided when the base was taken).
    allowed: bool,
}

/// An async framebuffer and the client buffer it shows.
struct Held {
    _fb: GbmFramebuffer,
    _buf: Buffer,
}

/// Per output.
#[derive(Default)]
pub struct HeadTear {
    base: Option<Base>,
    /// An async flip in flight (its page-flip event is the next vblank).
    pub pending: Option<()>,
    pending_held: Option<Held>,
    /// The async framebuffer on screen.
    shown: Option<Held>,
    /// Kept until the vsynced frame that replaced it is on screen.
    retired: Option<Held>,
    /// The last frame on screen went out async: the next vsynced frame must be full.
    pub need_full: bool,
    fails: u32,
    refused: Option<Id>,
    fb_prop: Option<property::Handle>,
    /// Async flips since the last stats line.
    pub count: u64,
}

/// Whether a frame differs from the base only by the fullscreen window's new commit.
pub fn pure(base: &[Snap], now: &[Snap], fs: &Id) -> bool {
    if base.len() != now.len() {
        return false;
    }
    let mut new = false;
    for (b, n) in base.iter().zip(now) {
        if b.id != n.id || b.geo != n.geo || b.src != n.src {
            return false;
        }
        if &n.id == fs {
            new = n.commit != b.commit;
        } else if n.commit != b.commit {
            return false;
        }
    }
    new
}

/// The dmabuf a surface shows now, and its kind (None: shm, no buffer, no modifier).
pub fn surface_buffer(surface: &WlSurface) -> Option<(Buffer, BufKind)> {
    let buf = smithay::backend::renderer::utils::with_renderer_surface_state(surface, |s| s.buffer().cloned()).flatten()?;
    let d = smithay::wayland::dmabuf::get_dmabuf(&buf).ok()?;
    let f = d.format();
    let size = d.size();
    let modifier: u64 = f.modifier.into();
    (f.modifier != smithay::backend::allocator::Modifier::Invalid)
        .then(|| (buf.clone(), BufKind { fourcc: f.code as u32, modifier, w: size.w, h: size.h }))
}

impl HeadTear {
    /// A vsynced frame was queued. `base`: it scanned the fullscreen window `fs` out (its
    /// elements and buffer), else None. Async framebuffers go once this frame is on screen.
    pub fn vsynced(&mut self, base: Option<(Id, Vec<Snap>, BufKind, bool)>) {
        if self.shown.is_some() {
            self.retired = self.shown.take();
        }
        self.need_full = false;
        if base.as_ref().map(|b| &b.0) != self.refused.as_ref() {
            self.refused = None;
            self.fails = 0;
        }
        self.base = base.map(|(fs, elements, buf, allowed)| Base { fs, elements, buf, allowed });
    }

    /// The vsynced frame is on screen: the async framebuffer it replaced can go.
    pub fn vsync_shown(&mut self) {
        self.retired = None;
    }

    /// The async flip is on screen.
    pub fn async_shown(&mut self) {
        self.pending = None;
        if let Some(h) = self.pending_held.take() {
            self.shown = Some(h);
        }
    }

    /// Whether this frame may go async (before the framebuffer is made).
    pub fn may(&self, fs: &Id, now: &[Snap], buf: &BufKind) -> bool {
        let Some(b) = &self.base else { return false };
        b.allowed && &b.fs == fs && self.refused.as_ref() != Some(fs) && &b.buf == buf && pure(&b.elements, now, fs)
    }

    /// The base's elements take the new frame's commits (the next async frame compares to it).
    fn advance(&mut self, now: Vec<Snap>) {
        if let Some(b) = self.base.as_mut() {
            b.elements = now;
        }
    }

    /// Something else is on screen now (session paused, output off, lock): no base, and the next
    /// vsynced frame must be full if async frames were shown.
    pub fn forget(&mut self) {
        self.base = None;
        self.pending = None;
        if let Some(h) = self.pending_held.take() {
            self.shown = Some(h);
        }
    }

    /// Flips `buffer` asynchronously onto `plane`. Ok(true): queued; Ok(false): not possible for
    /// this buffer (a vsynced frame shows it); Err: the kernel refused the commit.
    #[allow(clippy::too_many_arguments)]
    pub fn flip(
        &mut self,
        fd: &DrmDeviceFd,
        gbm: &GbmDevice<DrmDeviceFd>,
        plane: plane::Handle,
        fs: &Id,
        buffer: Buffer,
        now: Vec<Snap>,
    ) -> Result<bool, String> {
        let prop = match self.fb_prop {
            Some(p) => p,
            None => {
                let props = fd.get_properties(plane).map_err(|e| format!("plane properties: {e}"))?;
                let map = props.as_hashmap(fd).map_err(|e| format!("plane properties: {e}"))?;
                let p = map.get("FB_ID").ok_or("no FB_ID on the primary plane")?.handle();
                self.fb_prop = Some(p);
                p
            }
        };
        // Opaque like the DrmCompositor's own primary-plane scanout of a fullscreen window.
        let fb = match framebuffer_from_wayland_buffer(fd, gbm, &buffer, true) {
            Ok(Some(fb)) => fb,
            Ok(None) => return Ok(false),
            Err(e) => return self.failed(fs, format!("framebuffer: {e}")),
        };
        let mut req = AtomicModeReq::new();
        req.add_property(plane, prop, property::Value::Framebuffer(Some(*fb.as_ref())));
        let flags = AtomicCommitFlags::PAGE_FLIP_ASYNC | AtomicCommitFlags::PAGE_FLIP_EVENT | AtomicCommitFlags::NONBLOCK;
        if let Err(e) = fd.atomic_commit(flags, req) {
            return self.failed(fs, format!("async commit: {e}"));
        }
        self.pending = Some(());
        self.pending_held = Some(Held { _fb: fb, _buf: buffer });
        self.need_full = true;
        self.count += 1;
        self.advance(now);
        Ok(true)
    }

    fn failed(&mut self, fs: &Id, e: String) -> Result<bool, String> {
        self.fails += 1;
        if self.fails >= MAX_FAILS {
            self.refused = Some(fs.clone());
        }
        Err(e)
    }
}

/// The device can flip asynchronously in atomic commits (Linux 6.8+, the driver must allow it).
pub fn supported(fd: &DrmDeviceFd) -> bool {
    use smithay::reexports::drm::{Device as _, DriverCapability};
    fd.get_driver_capability(DriverCapability::AtomicASyncPageFlip).is_ok_and(|v| v == 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snap(id: &Id, commit: usize, x: i32) -> Snap {
        let mut c = CommitCounter::default();
        for _ in 0..commit {
            c.increment();
        }
        Snap { id: id.clone(), commit: c, geo: Rectangle::new((x, 0).into(), (10, 10).into()), src: Rectangle::new((0.0, 0.0).into(), (10.0, 10.0).into()) }
    }

    #[test]
    fn only_a_new_game_buffer_is_pure() {
        let (cursor, game, bg) = (Id::new(), Id::new(), Id::new());
        let base = vec![snap(&cursor, 1, 5), snap(&game, 3, 0), snap(&bg, 1, 0)];
        // A new game buffer, nothing else: async.
        assert!(pure(&base, &[snap(&cursor, 1, 5), snap(&game, 4, 0), snap(&bg, 1, 0)], &game));
        // Nothing new at all: no frame needed, not async.
        assert!(!pure(&base, &base, &game));
        // The pointer moved, or its image changed: vsynced.
        assert!(!pure(&base, &[snap(&cursor, 1, 6), snap(&game, 4, 0), snap(&bg, 1, 0)], &game));
        assert!(!pure(&base, &[snap(&cursor, 2, 5), snap(&game, 4, 0), snap(&bg, 1, 0)], &game));
        // A popup appeared, or the pointer went away: vsynced.
        let popup = Id::new();
        assert!(!pure(&base, &[snap(&popup, 1, 2), snap(&cursor, 1, 5), snap(&game, 4, 0), snap(&bg, 1, 0)], &game));
        assert!(!pure(&base, &[snap(&game, 4, 0), snap(&bg, 1, 0)], &game));
        // The game's element moved: vsynced.
        assert!(!pure(&base, &[snap(&cursor, 1, 5), snap(&game, 4, 1), snap(&bg, 1, 0)], &game));
    }

    #[test]
    fn may_needs_an_allowed_base_of_the_same_kind() {
        let game = Id::new();
        let kind = BufKind { fourcc: 1, modifier: 2, w: 10, h: 10 };
        let base = vec![snap(&game, 1, 0)];
        let now = vec![snap(&game, 2, 0)];
        let mut t = HeadTear::default();
        assert!(!t.may(&game, &now, &kind), "no base yet");
        t.vsynced(Some((game.clone(), base.clone(), kind, true)));
        assert!(t.may(&game, &now, &kind));
        assert!(!t.may(&game, &now, &BufKind { w: 20, ..kind }), "another buffer size");
        assert!(!t.may(&Id::new(), &now, &kind), "another window");
        t.vsynced(Some((game.clone(), base.clone(), kind, false)));
        assert!(!t.may(&game, &now, &kind), "not allowed");
        t.vsynced(None);
        assert!(!t.may(&game, &now, &kind), "no scanout");
    }

    #[test]
    fn refused_windows_stay_vsynced_until_another_window() {
        let game = Id::new();
        let kind = BufKind { fourcc: 1, modifier: 2, w: 10, h: 10 };
        let mut t = HeadTear::default();
        t.vsynced(Some((game.clone(), vec![snap(&game, 1, 0)], kind, true)));
        for _ in 0..MAX_FAILS {
            let _ = t.failed(&game, String::new());
        }
        // A vsynced frame of the same window keeps the refusal.
        t.vsynced(Some((game.clone(), vec![snap(&game, 2, 0)], kind, true)));
        assert!(!t.may(&game, &[snap(&game, 3, 0)], &kind));
        // Out of fullscreen and back: tried again.
        t.vsynced(None);
        t.vsynced(Some((game.clone(), vec![snap(&game, 4, 0)], kind, true)));
        assert!(t.may(&game, &[snap(&game, 5, 0)], &kind));
    }
}
