//! World surfaces (W3, luneo_world_surface_v1): luneod's own surfaces placed in world
//! coordinates (luneod's own pieces that move with the windows).
//! They move with the camera exactly as the windows do, so a flight or the map needs no work in
//! luneod. Places, z, tiling and alpha apply at once (no commit): luneod fades a halo by alpha.
//!
//! Stacking, front to back: top/overlay layers, surfaces with z >= 0, windows, z < 0 (on the map
//! the workspace cards lie under z > SKY_Z and over the rest), bottom/background layers.

use std::collections::HashMap;
use std::sync::Mutex;

use smithay::backend::renderer::element::surface::{WaylandSurfaceRenderElement, render_elements_from_surface_tree};
use smithay::backend::renderer::element::utils::RescaleRenderElement;
use smithay::backend::renderer::element::{Element, Id, Kind, RenderElement, UnderlyingStorage};
use smithay::backend::renderer::gles::{GlesFrame, GlesRenderer};
use smithay::backend::renderer::utils::{CommitCounter, DamageSet, OpaqueRegions};
use smithay::desktop::WindowSurfaceType;
use smithay::desktop::utils::{bbox_from_surface_tree, send_frames_surface_tree, under_from_surface_tree};
use smithay::output::Output;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, DataInit, Dispatch, DisplayHandle, New, Resource};
use smithay::utils::{Buffer as BufferCoords, Logical, Physical, Point, Rectangle, Scale, Transform};

use crate::backend::MapElement;
use crate::proto::server::luneo_world_surface_v1::{self, LuneoWorldSurfaceV1};
use crate::state::Wm;

/// The role name given to the wl_surface.
const ROLE: &str = "luneo_world_surface";
/// z at or below this is sky: on the map it lies under the workspace cards.
pub const SKY_Z: i32 = -1000;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Pos {
    None,
    At(i32, i32),
    /// Window id, corner (0 tl, 1 tr, 2 bl, 3 br), offset.
    Anchor(u32, u32, i32, i32),
    /// The header of a window (set_header, R3): window id, height. Drawn and hit with its window
    /// (look::window_elements, input), not with the other world surfaces.
    Header(u32, i32),
}

pub struct WorldSurf {
    pub res: LuneoWorldSurfaceV1,
    pub surface: WlSurface,
    pub pos: Pos,
    pub z: i32,
    /// Parallax depth in thousandths for a tiled surface, 0: not tiled.
    pub tile: u32,
    pub alpha: f32,
    seq: u64,
    /// Render ids of the tiles by their index (damage tracking needs one id per copy).
    tile_ids: Mutex<HashMap<(i64, i64, usize), Id>>,
}

#[derive(Default)]
pub struct World {
    pub surfs: Vec<WorldSurf>,
    seq: u64,
}

impl WorldSurf {
    fn header(&self) -> bool {
        matches!(self.pos, Pos::Header(..))
    }
}

impl Wm {
    /// The height of the header shown above a window now, 0 none: it has one (set_header) and
    /// is tiled, maximized or floated by the user; not fullscreen, minimized, a game or a dialog.
    pub fn header_h(&self, w: &crate::world::Win) -> i32 {
        if !w.placed || w.fullscreen || w.minimized || w.game {
            return 0;
        }
        if w.floating && self.ws.float_at(w.id).is_none() {
            return 0;
        }
        self.world.surfs.iter().find_map(|s| match s.pos {
            Pos::Header(id, h) if id == w.id && s.surface.is_alive() => Some(h),
            _ => None,
        }).unwrap_or(0)
    }

    /// The window at a world point, front to back as stacked, its headers counted as part of it
    /// (R3): the window, where its surface tree's origin lies, and the header's surface and
    /// top-left when the point is on the header. Space::element_under plus the headers.
    pub fn window_under(
        &self,
        pos: Point<f64, Logical>,
    ) -> Option<(smithay::desktop::Window, Point<i32, Logical>, Option<(WlSurface, Point<i32, Logical>)>)> {
        use smithay::desktop::space::SpaceElement;
        self.space.elements().rev().find_map(|e| {
            let loc = self.space.element_location(e)? - e.geometry().loc;
            if let Some(w) = self.win_by_window(e)
                && let Some((s, r)) = self.header_of(w.id)
                && r.to_f64().contains(pos)
            {
                return Some((e.clone(), loc, Some((s, r.loc))));
            }
            let bbox = e.bbox();
            let inside = Rectangle::new(bbox.loc + loc, bbox.size).to_f64().contains(pos);
            (inside && e.is_in_input_region(&(pos - loc.to_f64()))).then(|| (e.clone(), loc, None))
        })
    }

    /// A window's header surface and its place in the world, when shown.
    pub fn header_of(&self, id: u32) -> Option<(WlSurface, Rectangle<i32, Logical>)> {
        let s = self.world.surfs.iter().find(|s| matches!(s.pos, Pos::Header(w, _) if w == id))?;
        Some((s.surface.clone(), rect(self, s)?))
    }
}

/// set_header (v19): `res` becomes the header of `window`, `height` high (0: none).
pub fn set_header(wm: &mut Wm, res: &LuneoWorldSurfaceV1, window: u32, height: u32) {
    let height = height.min(200) as i32;
    let mut touched = vec![window];
    for s in wm.world.surfs.iter_mut() {
        if s.res == *res {
            if let Pos::Header(old, _) = s.pos {
                touched.push(old);
            }
            s.pos = if height > 0 { Pos::Header(window, height) } else { Pos::None };
        } else if matches!(s.pos, Pos::Header(w, _) if w == window) {
            // One header per window: the later one replaces it.
            s.pos = Pos::None;
        }
    }
    header_changed(wm, &touched);
}

/// A header came or went: the windows' content sizes and flags change.
fn header_changed(wm: &mut Wm, wins: &[u32]) {
    for id in wins {
        if wm.win(*id).is_some() {
            wm.windows_dirty.insert(*id);
            wm.places_dirty.insert(*id);
        }
    }
    wm.relayout();
}

/// get_world_surface: gives `surface` the role.
pub fn create(wm: &mut Wm, id: New<LuneoWorldSurfaceV1>, surface: WlSurface, init: &mut DataInit<'_, Wm>) {
    let res = init.init(id, ());
    if smithay::wayland::compositor::give_role(&surface, ROLE).is_err() {
        res.post_error(luneo_world_surface_v1::Error::Role, "the surface has another role");
        return;
    }
    if let Some(o) = &wm.output {
        o.enter(&surface);
    }
    wm.send_scale(&surface);
    wm.world.seq += 1;
    let seq = wm.world.seq;
    wm.world.surfs.push(WorldSurf {
        res,
        surface,
        pos: Pos::None,
        z: -1,
        tile: 0,
        alpha: 1.0,
        seq,
        tile_ids: Mutex::new(HashMap::new()),
    });
    wm.world.surfs.sort_by_key(|s| (s.z, s.seq));
}

/// The surfaces' wl_surfaces (scale changes).
pub fn surfaces(wm: &Wm) -> Vec<WlSurface> {
    wm.world.surfs.iter().filter(|s| s.surface.is_alive()).map(|s| s.surface.clone()).collect()
}

/// Where a surface lies in the world (None: no place, no buffer, its window gone).
pub fn rect(wm: &Wm, s: &WorldSurf) -> Option<Rectangle<i32, Logical>> {
    if !s.surface.is_alive() {
        return None;
    }
    let size = bbox_from_surface_tree(&s.surface, (0, 0)).size;
    if size.w <= 0 || size.h <= 0 {
        return None;
    }
    let loc: Point<i32, Logical> = match s.pos {
        Pos::None => return None,
        Pos::At(x, y) => (x, y).into(),
        Pos::Anchor(win, corner, dx, dy) => {
            let w = wm.win(win).filter(|w| w.placed)?;
            let g = wm.space.element_geometry(&w.window)?;
            let x = if corner & 1 == 1 { g.loc.x + g.size.w } else { g.loc.x };
            let y = if corner & 2 == 2 { g.loc.y + g.size.h } else { g.loc.y };
            (x + dx, y + dy).into()
        }
        Pos::Header(win, _) => {
            let w = wm.win(win).filter(|w| w.placed)?;
            let h = wm.header_h(w);
            if h <= 0 {
                return None;
            }
            let g = wm.space.element_geometry(&w.window)?;
            (g.loc.x, g.loc.y - h).into()
        }
    };
    Some(Rectangle::new(loc, size))
}

/// A tile of a tiled surface: the surface's element with an id of its own per copy.
pub struct Tile {
    inner: WaylandSurfaceRenderElement<GlesRenderer>,
    id: Id,
}

impl Element for Tile {
    fn id(&self) -> &Id {
        &self.id
    }
    fn current_commit(&self) -> CommitCounter {
        self.inner.current_commit()
    }
    fn location(&self, scale: Scale<f64>) -> Point<i32, Physical> {
        self.inner.location(scale)
    }
    fn src(&self) -> Rectangle<f64, BufferCoords> {
        self.inner.src()
    }
    fn transform(&self) -> Transform {
        self.inner.transform()
    }
    fn geometry(&self, scale: Scale<f64>) -> Rectangle<i32, Physical> {
        self.inner.geometry(scale)
    }
    fn damage_since(&self, scale: Scale<f64>, commit: Option<CommitCounter>) -> DamageSet<i32, Physical> {
        self.inner.damage_since(scale, commit)
    }
    fn opaque_regions(&self, scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        self.inner.opaque_regions(scale)
    }
    fn alpha(&self) -> f32 {
        self.inner.alpha()
    }
    fn kind(&self) -> Kind {
        self.inner.kind()
    }
}

impl RenderElement<GlesRenderer> for Tile {
    fn draw(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        src: Rectangle<f64, BufferCoords>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
    ) -> Result<(), <GlesRenderer as smithay::backend::renderer::RendererSuper>::Error> {
        self.inner.draw(frame, src, dst, damage, opaque_regions)
    }
    fn underlying_storage(&self, renderer: &mut GlesRenderer) -> Option<UnderlyingStorage<'_>> {
        self.inner.underlying_storage(renderer)
    }
}

/// How world points become screen points for this frame.
#[derive(Clone, Copy)]
pub enum Proj {
    /// At rest or flying: the output's integer place in the world (as the windows are drawn).
    Rest(Point<i32, Logical>),
    /// The map: crate::map::to_screen, scaled by zoom; `origin` is the world point at the
    /// screen's top-left (for the tiles' parallax).
    Map { zoom: f64, origin: Point<f64, Logical> },
}

/// World surfaces' elements, front to back, split into those above the windows, those below
/// (z > SKY_Z) and the sky (z <= SKY_Z).
pub fn elements(
    wm: &Wm,
    renderer: &mut GlesRenderer,
    output: &Output,
    proj: Proj,
) -> (Vec<MapElement>, Vec<MapElement>, Vec<MapElement>) {
    let os = output.current_scale().fractional_scale();
    let view = wm.space.output_geometry(output).map(|g| g.size).unwrap_or_default();
    let (mut above, mut below, mut sky) = (Vec::new(), Vec::new(), Vec::new());
    for s in wm.world.surfs.iter().rev().filter(|s| !s.header()) {
        let Some(r) = rect(wm, s) else { continue };
        let target = if s.z >= 0 {
            &mut above
        } else if s.z > SKY_Z {
            &mut below
        } else {
            &mut sky
        };
        if s.tile > 0 {
            tiles(s, r, renderer, proj, view, os, target);
            continue;
        }
        // Out of view: no elements (far from the camera).
        let seen = match proj {
            Proj::Rest(out) => Rectangle::new(r.loc - out, r.size).overlaps(Rectangle::from_size(view)),
            Proj::Map { zoom, .. } => {
                let p = crate::map::to_screen(wm, r.loc.to_f64());
                let (w, h) = (r.size.w as f64 * zoom, r.size.h as f64 * zoom);
                p.x + w > 0.0 && p.y + h > 0.0 && p.x < view.w as f64 && p.y < view.h as f64
            }
        };
        if !seen {
            continue;
        }
        match proj {
            Proj::Rest(out) => {
                let at = (r.loc - out).to_physical_precise_round(os);
                target.extend(
                    render_elements_from_surface_tree::<_, WaylandSurfaceRenderElement<GlesRenderer>>(
                        renderer,
                        &s.surface,
                        at,
                        os,
                        s.alpha,
                        Kind::Unspecified,
                    )
                    .into_iter()
                    .map(MapElement::from),
                );
            }
            Proj::Map { zoom, .. } => {
                let p = crate::map::to_screen(wm, r.loc.to_f64());
                let at = Point::<i32, Physical>::from(((p.x * os).round() as i32, (p.y * os).round() as i32));
                let elems = render_elements_from_surface_tree::<_, WaylandSurfaceRenderElement<GlesRenderer>>(
                    renderer,
                    &s.surface,
                    at,
                    os,
                    s.alpha,
                    Kind::Unspecified,
                );
                target.extend(elems.into_iter().map(|e| MapElement::from(RescaleRenderElement::from_element(e, at, zoom))));
            }
        }
    }
    (above, below, sky)
}

/// The copies of a tiled surface covering the output.
fn tiles(
    s: &WorldSurf,
    r: Rectangle<i32, Logical>,
    renderer: &mut GlesRenderer,
    proj: Proj,
    view: smithay::utils::Size<i32, Logical>,
    os: f64,
    out: &mut Vec<MapElement>,
) {
    let d = s.tile as f64 / 1000.0;
    // The world point at the screen's top-left; the tiles move d times as far.
    let cam = match proj {
        Proj::Rest(o) => o.to_f64(),
        Proj::Map { origin, .. } => origin,
    };
    let (tw, th) = (r.size.w as f64, r.size.h as f64);
    // Screen place of the tile at index (0, 0).
    let ox = (r.loc.x as f64 - cam.x * d).round();
    let oy = (r.loc.y as f64 - cam.y * d).round();
    let i0 = (-ox / tw).floor() as i64;
    let j0 = (-oy / th).floor() as i64;
    let ni = (view.w as f64 / tw).ceil() as i64 + 1;
    let nj = (view.h as f64 / th).ceil() as i64 + 1;
    let mut ids = s.tile_ids.lock().unwrap();
    // Copies that went out of view give their ids back (no growth over a long flight).
    ids.retain(|(i, j, _), _| (*i - i0).abs() <= ni + 1 && (*j - j0).abs() <= nj + 1);
    for j in j0..j0 + nj {
        for i in i0..i0 + ni {
            let x = ox + i as f64 * tw;
            let y = oy + j as f64 * th;
            let at = Point::<i32, Physical>::from(((x * os).round() as i32, (y * os).round() as i32));
            let elems = render_elements_from_surface_tree::<_, WaylandSurfaceRenderElement<GlesRenderer>>(
                renderer,
                &s.surface,
                at,
                os,
                s.alpha,
                Kind::Unspecified,
            );
            for (k, e) in elems.into_iter().enumerate() {
                let id = ids.entry((i, j, k)).or_insert_with(Id::new).clone();
                out.push(MapElement::from(Tile { inner: e, id }));
            }
        }
    }
}

/// The world surface under a global (world) point with input: those above the windows when
/// `above`, else those below (sky and tiles take none).
pub fn under(wm: &Wm, pos: Point<f64, Logical>, above: bool) -> Option<(WlSurface, Point<f64, Logical>)> {
    wm.world.surfs.iter().rev().filter(|s| s.tile == 0 && !s.header() && (s.z >= 0) == above && s.z > SKY_Z).find_map(|s| {
        let r = rect(wm, s)?;
        if !r.to_f64().contains(pos) {
            return None;
        }
        under_from_surface_tree(&s.surface, pos, r.loc, WindowSurfaceType::ALL).map(|(s, l)| (s, l.to_f64()))
    })
}

/// Frame callbacks for the surfaces in view.
pub fn send_frames(
    wm: &Wm,
    output: &Output,
    now: std::time::Duration,
    view: Rectangle<i32, Logical>,
    all: bool,
    released: &mut crate::games::Released,
) {
    let throttle = Some(std::time::Duration::from_millis(995));
    for s in &wm.world.surfs {
        let seen = s.tile > 0 || all || rect(wm, s).is_some_and(|r| r.overlaps(view));
        if s.surface.is_alive() {
            send_frames_surface_tree(&s.surface, output, now, throttle, |_, _| seen.then(|| output.clone()));
            released.tree(&s.surface, now, seen);
        }
    }
}

fn changed(wm: &mut Wm) {
    wm.schedule_redraw();
}

impl Dispatch<LuneoWorldSurfaceV1, ()> for Wm {
    fn request(
        wm: &mut Wm,
        _client: &Client,
        resource: &LuneoWorldSurfaceV1,
        request: luneo_world_surface_v1::Request,
        _: &(),
        _dh: &DisplayHandle,
        _init: &mut DataInit<'_, Wm>,
    ) {
        use luneo_world_surface_v1::Request as R;
        let Some(i) = wm.world.surfs.iter().position(|s| s.res == *resource) else { return };
        let s = &mut wm.world.surfs[i];
        let header = match s.pos {
            Pos::Header(w, _) => Some(w),
            _ => None,
        };
        match request {
            R::Destroy => {
                wm.world.surfs.remove(i);
                if let Some(w) = header {
                    header_changed(wm, &[w]);
                }
            }
            R::Place { .. } | R::Anchor { .. } | R::SetZ { .. } if header.is_some() => {}
            R::Place { x, y } => s.pos = Pos::At(x, y),
            R::Anchor { window, corner, dx, dy } => {
                let corner = match corner.into_result() {
                    Ok(c) => c as u32,
                    Err(_) => 0,
                };
                s.pos = Pos::Anchor(window, corner, dx, dy);
            }
            R::SetZ { z } => {
                s.z = z;
                wm.world.surfs.sort_by_key(|s| (s.z, s.seq));
            }
            R::SetTile { depth } => s.tile = depth,
            R::SetAlpha { alpha } => s.alpha = (alpha.min(1000) as f32) / 1000.0,
        }
        changed(wm);
    }

    fn destroyed(wm: &mut Wm, _client: smithay::reexports::wayland_server::backend::ClientId, resource: &LuneoWorldSurfaceV1, _: &()) {
        let header: Vec<u32> = wm
            .world
            .surfs
            .iter()
            .filter(|s| s.res.id() == resource.id())
            .filter_map(|s| match s.pos {
                Pos::Header(w, _) => Some(w),
                _ => None,
            })
            .collect();
        wm.world.surfs.retain(|s| s.res.id() != resource.id());
        if !header.is_empty() {
            header_changed(wm, &header);
        }
        wm.schedule_redraw();
    }
}
