//! World surfaces (W3, luneo_world_surface_v1): luneod's own surfaces that luneo-wm places in the
//! world, so they move with the windows exactly (on the map too). Nothing uses them since the
//! islands went (R1, SPEC 2026-12-16): the island column, halos, lines and sky were drawn this
//! way. R3's header above each window (SPEC 2026-12-16) is meant to use them again.

use smithay_client_toolkit::dispatch2::Dispatch2;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, QueueHandle};

use crate::app::{App, GlobalData};
use crate::wmc::proto::luneo_world_surface_v1::{self as ws, LuneoWorldSurfaceV1 as Obj};

/// The role object of a world surface and its wl_surface (destroyed with it).
pub struct Shell {
    pub obj: Obj,
    pub surface: WlSurface,
}

impl Drop for Shell {
    fn drop(&mut self) {
        self.obj.destroy();
        self.surface.destroy();
    }
}

/// Gives a new wl_surface the world surface role (None: not on luneo-wm).
pub fn shell(app: &App, surface: WlSurface, qh: &QueueHandle<App>) -> Option<Shell> {
    let wm = app.core.wm.wm.as_ref()?;
    let obj = wm.get_world_surface(&surface, qh, GlobalData);
    Some(Shell { obj, surface })
}

impl Dispatch2<Obj, App> for GlobalData {
    fn event(&self, _: &mut App, _: &Obj, _: ws::Event, _: &Connection, _: &QueueHandle<App>) {}
}
