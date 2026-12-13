//! ext-foreign-toplevel-list-v1 (W7): every placed window as a toplevel handle. The identifier
//! is the window's luneo_wm_v1 id as luneod writes window addresses (`0x<id in hex>`), so a
//! window luneod knows can be named to the capture protocol (ext-foreign-toplevel image capture
//! source) without a lookup. Synced from `Wm::wins` after every dispatch (`sync`): a title change
//! costs a compare, listeners hear only real changes.

use smithay::reexports::wayland_protocols::ext::foreign_toplevel_list::v1::server::{
    ext_foreign_toplevel_handle_v1::{self, ExtForeignToplevelHandleV1},
    ext_foreign_toplevel_list_v1::{self, ExtForeignToplevelListV1},
};
use smithay::reexports::wayland_server::{Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource};

use crate::state::Wm;

/// The identifier of window `id` (luneod's window address).
pub fn identifier(id: u32) -> String {
    format!("0x{id:x}")
}

/// What the lists were told about one window.
struct Known {
    id: u32,
    title: String,
    app_id: String,
    handles: Vec<ExtForeignToplevelHandleV1>,
}

#[derive(Default)]
pub struct Toplevels {
    lists: Vec<ExtForeignToplevelListV1>,
    known: Vec<Known>,
}

/// User data of a handle: the window id.
pub struct HandleData(pub u32);

/// Global data: the display, to look at a client's process. The list names every window and its
/// title, so it is privileged like capture (privileged.rs).
pub struct ListGlobal(DisplayHandle);

pub fn init(dh: &DisplayHandle) {
    dh.create_global::<Wm, ExtForeignToplevelListV1, ListGlobal>(1, ListGlobal(dh.clone()));
}

/// The window id a handle names (None once the window is gone).
pub fn window_of(wm: &Wm, handle: &ExtForeignToplevelHandleV1) -> Option<u32> {
    let id = handle.data::<HandleData>()?.0;
    wm.win(id).map(|_| id)
}

fn announce(dh: &DisplayHandle, list: &ExtForeignToplevelListV1, k: &mut Known) {
    let Ok(client) = dh.get_client(list.id()) else { return };
    let Ok(h) = client.create_resource::<ExtForeignToplevelHandleV1, _, Wm>(dh, list.version(), HandleData(k.id)) else {
        return;
    };
    list.toplevel(&h);
    h.identifier(identifier(k.id));
    h.title(k.title.clone());
    h.app_id(k.app_id.clone());
    h.done();
    k.handles.push(h);
}

/// Brings every list up to date with the placed windows.
pub fn sync(wm: &mut Wm) {
    let t = &mut wm.capture.toplevels;
    if t.lists.is_empty() && t.known.is_empty() {
        return;
    }
    let dh = wm.dh.clone();
    let wins: Vec<(u32, &str, &str)> =
        wm.wins.iter().filter(|w| w.placed).map(|w| (w.id, w.title.as_str(), w.app_id.as_str())).collect();
    let t = &mut wm.capture.toplevels;
    t.known.retain_mut(|k| {
        if wins.iter().any(|(id, _, _)| *id == k.id) {
            return true;
        }
        for h in &k.handles {
            if h.is_alive() {
                h.closed();
            }
        }
        false
    });
    for (id, title, app_id) in wins {
        match t.known.iter_mut().find(|k| k.id == id) {
            Some(k) => {
                if k.title == title && k.app_id == app_id {
                    continue;
                }
                k.handles.retain(|h| h.is_alive());
                for h in &k.handles {
                    if k.title != title {
                        h.title(title.to_string());
                    }
                    if k.app_id != app_id {
                        h.app_id(app_id.to_string());
                    }
                    h.done();
                }
                k.title = title.to_string();
                k.app_id = app_id.to_string();
            }
            None => {
                let mut k = Known { id, title: title.to_string(), app_id: app_id.to_string(), handles: Vec::new() };
                for l in &t.lists {
                    announce(&dh, l, &mut k);
                }
                t.known.push(k);
            }
        }
    }
}

impl GlobalDispatch<ExtForeignToplevelListV1, ListGlobal> for Wm {
    fn bind(
        wm: &mut Wm,
        dh: &DisplayHandle,
        _client: &Client,
        resource: New<ExtForeignToplevelListV1>,
        _: &ListGlobal,
        init: &mut DataInit<'_, Wm>,
    ) {
        let list = init.init(resource, ());
        // Known windows first (sync fills `known` only while a list exists).
        let wins: Vec<(u32, String, String)> =
            wm.wins.iter().filter(|w| w.placed).map(|w| (w.id, w.title.clone(), w.app_id.clone())).collect();
        let t = &mut wm.capture.toplevels;
        for (id, title, app_id) in wins {
            if !t.known.iter().any(|k| k.id == id) {
                t.known.push(Known { id, title, app_id, handles: Vec::new() });
            }
        }
        for k in &mut t.known {
            announce(dh, &list, k);
        }
        t.lists.push(list);
    }

    fn can_view(client: Client, g: &ListGlobal) -> bool {
        crate::privileged::may_capture(&g.0, &client)
    }
}

impl Dispatch<ExtForeignToplevelListV1, ()> for Wm {
    fn request(
        wm: &mut Wm,
        _client: &Client,
        resource: &ExtForeignToplevelListV1,
        request: ext_foreign_toplevel_list_v1::Request,
        _: &(),
        _dh: &DisplayHandle,
        _init: &mut DataInit<'_, Wm>,
    ) {
        match request {
            ext_foreign_toplevel_list_v1::Request::Stop => {
                wm.capture.toplevels.lists.retain(|l| l != resource);
                resource.finished();
            }
            ext_foreign_toplevel_list_v1::Request::Destroy => {
                wm.capture.toplevels.lists.retain(|l| l != resource);
            }
            _ => {}
        }
    }

    fn destroyed(wm: &mut Wm, _client: smithay::reexports::wayland_server::backend::ClientId, resource: &ExtForeignToplevelListV1, _: &()) {
        wm.capture.toplevels.lists.retain(|l| l != resource);
    }
}

impl Dispatch<ExtForeignToplevelHandleV1, HandleData> for Wm {
    fn request(
        _wm: &mut Wm,
        _client: &Client,
        _resource: &ExtForeignToplevelHandleV1,
        _request: ext_foreign_toplevel_handle_v1::Request,
        _: &HandleData,
        _dh: &DisplayHandle,
        _init: &mut DataInit<'_, Wm>,
    ) {
    }

    fn destroyed(
        wm: &mut Wm,
        _client: smithay::reexports::wayland_server::backend::ClientId,
        resource: &ExtForeignToplevelHandleV1,
        data: &HandleData,
    ) {
        if let Some(k) = wm.capture.toplevels.known.iter_mut().find(|k| k.id == data.0) {
            k.handles.retain(|h| h != resource);
        }
    }
}
