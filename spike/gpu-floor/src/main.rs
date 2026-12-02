//! GPU floor: the cheapest possible GPU client. Same two layer surfaces as the info panel,
//! an EGL + GLES2 context, one glClear per surface, then idle. Any real GPU renderer
//! (text, shapes, glyph atlas) costs at least this much.

use std::ffi::c_void;

use khronos_egl as egl;
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState},
    delegate_dispatch2, delegate_registry,
    output::{OutputHandler, OutputState},
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    shell::{
        WaylandSurface,
        wlr_layer::{Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface, LayerSurfaceConfigure},
    },
};
use wayland_client::{Connection, Proxy, QueueHandle, globals::registry_queue_init, protocol::{wl_output, wl_surface}};

type GlClearColor = unsafe extern "C" fn(f32, f32, f32, f32);
type GlClear = unsafe extern "C" fn(u32);
const GL_COLOR_BUFFER_BIT: u32 = 0x4000;

struct Gpu {
    egl: egl::Instance<egl::Static>,
    display: egl::Display,
    config: egl::Config,
    ctx: egl::Context,
    clear_color: GlClearColor,
    clear: GlClear,
}

struct Surf {
    layer: LayerSurface,
    win: Option<(wayland_egl::WlEglSurface, egl::Surface)>,
}

struct App {
    registry_state: RegistryState,
    output_state: OutputState,
    gpu: Gpu,
    surfs: Vec<Surf>,
}

fn main() {
    let start = std::time::Instant::now();
    let conn = Connection::connect_to_env().expect("wayland");
    let (globals, mut queue) = registry_queue_init::<App>(&conn).expect("registry");
    let qh = queue.handle();
    let compositor = CompositorState::bind(&globals, &qh).expect("compositor");
    let layer_shell = LayerShell::bind(&globals, &qh).expect("layer shell");

    let egl = egl::Instance::new(egl::Static);
    let display = unsafe { egl.get_display(conn.backend().display_ptr() as *mut c_void) }.expect("egl display");
    egl.initialize(display).expect("egl init");
    egl.bind_api(egl::OPENGL_ES_API).expect("bind api");
    let attrs = [
        egl::RED_SIZE, 8, egl::GREEN_SIZE, 8, egl::BLUE_SIZE, 8, egl::ALPHA_SIZE, 8,
        egl::RENDERABLE_TYPE, egl::OPENGL_ES2_BIT, egl::NONE,
    ];
    let config = egl.choose_first_config(display, &attrs).expect("config").expect("no config");
    let ctx = egl
        .create_context(display, config, None, &[egl::CONTEXT_CLIENT_VERSION, 2, egl::NONE])
        .expect("context");
    let proc_addr = |n: &str| egl.get_proc_address(n).expect("gl fn") as *const c_void;
    let clear_color: GlClearColor = unsafe { std::mem::transmute(proc_addr("glClearColor")) };
    let clear: GlClear = unsafe { std::mem::transmute(proc_addr("glClear")) };

    let mut app = App {
        registry_state: RegistryState::new(&globals),
        output_state: OutputState::new(&globals, &qh),
        gpu: Gpu { egl, display, config, ctx, clear_color, clear },
        surfs: Vec::new(),
    };

    for (anchor, size, margin) in [
        (Anchor::TOP | Anchor::LEFT | Anchor::RIGHT, (0, 36), (0, 0)),
        (Anchor::TOP | Anchor::RIGHT, (380, 480), (46, 0)),
    ] {
        let surface = compositor.create_surface(&qh);
        let layer = layer_shell.create_layer_surface(&qh, surface, Layer::Overlay, Some("luneo-spike"), None);
        layer.set_anchor(anchor);
        layer.set_size(size.0, size.1);
        layer.set_margin(margin.0, margin.1, 0, 0);
        layer.set_exclusive_zone(-1);
        layer.set_keyboard_interactivity(KeyboardInteractivity::None);
        layer.commit();
        app.surfs.push(Surf { layer, win: None });
    }

    let mut first = true;
    loop {
        queue.blocking_dispatch(&mut app).expect("dispatch");
        if first && app.surfs.iter().all(|s| s.win.is_some()) {
            first = false;
            println!("{{\"first_frame_ms\":{:.2}}}", start.elapsed().as_secs_f64() * 1000.0);
        }
    }
}

impl LayerShellHandler for App {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &LayerSurface) {
        std::process::exit(0);
    }
    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface, cfg: LayerSurfaceConfigure, _: u32) {
        let g = &self.gpu;
        let Some(s) = self.surfs.iter_mut().find(|s| &s.layer == layer) else { return };
        if s.win.is_some() {
            return;
        }
        let (w, h) = (cfg.new_size.0 as i32, cfg.new_size.1 as i32);
        let wl_egl = wayland_egl::WlEglSurface::new(layer.wl_surface().id(), w, h).expect("wl_egl");
        let esurf = unsafe {
            g.egl.create_window_surface(g.display, g.config, wl_egl.ptr() as egl::NativeWindowType, None)
        }
        .expect("egl surface");
        g.egl.make_current(g.display, Some(esurf), Some(esurf), Some(g.ctx)).expect("make current");
        unsafe {
            (g.clear_color)(0.0, 0.0, 0.0, 1.0);
            (g.clear)(GL_COLOR_BUFFER_BIT);
        }
        g.egl.swap_buffers(g.display, esurf).expect("swap");
        s.win = Some((wl_egl, esurf));
    }
}

impl CompositorHandler for App {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: i32) {}
    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {}
    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
}

impl OutputHandler for App {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl ProvidesRegistryState for App {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState];
}

delegate_registry!(App);
delegate_dispatch2!(App);
