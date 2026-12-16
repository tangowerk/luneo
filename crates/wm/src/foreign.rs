//! xdg-foreign, unstable v1 and v2, the exporter side (B-173): a client names one of its windows
//! by a handle it can hand to another process. Apps pass it to the portals as their
//! `parent_window` (`wayland:<handle>`); luneo-wm tells luneo_wm_v1 clients which window a handle
//! names (window_handle, v16), so luneod's file chooser opens over the window that asked.
//!
//! No importer: luneo's own dialogs aren't xdg toplevels, and an importer that parents another
//! client's toplevel would let any client re-parent a window it doesn't own.

use std::collections::HashMap;
use std::io::Read;

use smithay::reexports::wayland_protocols::xdg::foreign::zv1::server::{
    zxdg_exported_v1::{self, ZxdgExportedV1},
    zxdg_exporter_v1::{self, ZxdgExporterV1},
};
use smithay::reexports::wayland_protocols::xdg::foreign::zv2::server::{
    zxdg_exported_v2::{self, ZxdgExportedV2},
    zxdg_exporter_v2::{self, ZxdgExporterV2},
};
use smithay::reexports::wayland_server::backend::ClientId;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New};

use crate::state::Wm;

/// Exported surfaces by handle.
#[derive(Default)]
pub struct Foreign {
    exported: HashMap<String, WlSurface>,
}

impl Foreign {
    pub fn new(dh: &DisplayHandle) -> Foreign {
        dh.create_global::<Wm, ZxdgExporterV1, _>(1, ());
        dh.create_global::<Wm, ZxdgExporterV2, _>(1, ());
        Foreign::default()
    }

    /// The portal handles (`wayland:<handle>`) that name `surface`.
    pub fn handles_of(&self, surface: &WlSurface) -> Vec<String> {
        let mut v: Vec<String> = self.exported.iter().filter(|(_, s)| *s == surface).map(|(h, _)| format!("wayland:{h}")).collect();
        v.sort();
        v
    }
}

/// 32 random hex digits (the protocol wants an unguessable string).
fn new_handle() -> String {
    let mut b = [0u8; 16];
    if std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b)).is_err() {
        // Never seen; still unique while luneo-wm runs.
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        b = t.to_le_bytes();
    }
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// A surface was exported: remember it, and the window it belongs to goes out again with its handle.
fn exported(wm: &mut Wm, surface: WlSurface) -> String {
    let h = new_handle();
    if let Some(id) = wm.wins.iter().find(|w| w.surface().as_ref() == Some(&surface)).map(|w| w.id) {
        wm.windows_dirty.insert(id);
        crate::proto::changed(wm);
    }
    wm.foreign.exported.insert(h.clone(), surface);
    h
}

impl GlobalDispatch<ZxdgExporterV2, ()> for Wm {
    fn bind(_: &mut Wm, _: &DisplayHandle, _: &Client, resource: New<ZxdgExporterV2>, _: &(), init: &mut DataInit<'_, Wm>) {
        init.init(resource, ());
    }
}

impl Dispatch<ZxdgExporterV2, ()> for Wm {
    fn request(
        wm: &mut Wm,
        _: &Client,
        _: &ZxdgExporterV2,
        request: zxdg_exporter_v2::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Wm>,
    ) {
        if let zxdg_exporter_v2::Request::ExportToplevel { id, surface } = request {
            let h = exported(wm, surface);
            init.init(id, h.clone()).handle(h);
        }
    }
}

impl Dispatch<ZxdgExportedV2, String> for Wm {
    fn request(_: &mut Wm, _: &Client, _: &ZxdgExportedV2, _: zxdg_exported_v2::Request, _: &String, _: &DisplayHandle, _: &mut DataInit<'_, Wm>) {}

    fn destroyed(wm: &mut Wm, _: ClientId, _: &ZxdgExportedV2, h: &String) {
        wm.foreign.exported.remove(h);
    }
}

impl GlobalDispatch<ZxdgExporterV1, ()> for Wm {
    fn bind(_: &mut Wm, _: &DisplayHandle, _: &Client, resource: New<ZxdgExporterV1>, _: &(), init: &mut DataInit<'_, Wm>) {
        init.init(resource, ());
    }
}

impl Dispatch<ZxdgExporterV1, ()> for Wm {
    fn request(
        wm: &mut Wm,
        _: &Client,
        _: &ZxdgExporterV1,
        request: zxdg_exporter_v1::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Wm>,
    ) {
        if let zxdg_exporter_v1::Request::Export { id, surface } = request {
            let h = exported(wm, surface);
            init.init(id, h.clone()).handle(h);
        }
    }
}

impl Dispatch<ZxdgExportedV1, String> for Wm {
    fn request(_: &mut Wm, _: &Client, _: &ZxdgExportedV1, _: zxdg_exported_v1::Request, _: &String, _: &DisplayHandle, _: &mut DataInit<'_, Wm>) {}

    fn destroyed(wm: &mut Wm, _: ClientId, _: &ZxdgExportedV1, h: &String) {
        wm.foreign.exported.remove(h);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn handles_are_long_and_differ() {
        let (a, b) = (super::new_handle(), super::new_handle());
        assert_eq!(a.len(), 32);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }
}
