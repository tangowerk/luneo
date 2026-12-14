//! Stacking of layer surfaces within one layer (A-09): the one mapped last is on top, as on
//! Hyprland. Smithay's layer map keeps the order the surfaces were created in, but luneod creates
//! its panel once and maps it again with every show (null buffer in between): a dialog created
//! later (Setup's "Keep?") must still cover a panel shown after it, and the panel shown again must
//! cover an older dialog. `Wm::mapped_layers` is the map order (state.rs layer_commit).

use smithay::desktop::{LayerMap, LayerSurface};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point};
use smithay::wayland::shell::wlr_layer::Layer;

/// The surfaces on `layer`, back to front: never mapped ones first (in the map's order), then by
/// the time they were mapped.
pub fn stack(map: &LayerMap, layer: Layer, mapped: &[WlSurface]) -> Vec<LayerSurface> {
    let all: Vec<LayerSurface> = map.layers_on(layer).cloned().collect();
    order(all, mapped, |l| l.wl_surface())
}

/// The front-most surface on `layer` whose surface or popups contain `point` (output
/// coordinates), as Smithay's `LayerMap::layer_under` but in [`stack`] order.
pub fn under(map: &LayerMap, layer: Layer, point: Point<f64, Logical>, mapped: &[WlSurface]) -> Option<LayerSurface> {
    stack(map, layer, mapped).into_iter().rev().find(|l| {
        let Some(geo) = map.layer_geometry(l) else { return false };
        // layer_geometry is the bbox at the surface's location; the popups' box is relative to
        // the same origin.
        let mut bbox = l.bbox_with_popups();
        bbox.loc += geo.loc - l.bbox().loc;
        bbox.to_f64().contains(point)
    })
}

/// `items` sorted by their key's place in `mapped` (stable: unknown keys first, in their order).
fn order<T, K: PartialEq>(mut items: Vec<T>, mapped: &[K], key: impl Fn(&T) -> &K) -> Vec<T> {
    items.sort_by_key(|i| mapped.iter().position(|m| m == key(i)).map_or(0, |p| p + 1));
    items
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_surface_mapped_last_is_on_top() {
        // Created: panel, dialog. Mapped: dialog, then the panel again (shown after the dialog).
        let created = vec!["panel", "dialog", "osd"];
        assert_eq!(order(created.clone(), &["dialog", "panel"], |s| s), ["osd", "dialog", "panel"]);
        // Panel open first, the dialog appears: the dialog covers it.
        assert_eq!(order(created.clone(), &["panel", "dialog"], |s| s), ["osd", "panel", "dialog"]);
        // Nothing mapped: the creation order stays.
        assert_eq!(order(created, &[] as &[&str], |s| s), ["panel", "dialog", "osd"]);
    }
}
