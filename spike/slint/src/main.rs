//! Variant B: Slint with its software renderer on a minimal custom platform.
//! Wayland handling is the shared spike code; Slint only paints into the shm buffer.

use std::{cell::RefCell, rc::Rc, time::Instant};

use slint::{
    ComponentHandle, ModelRc, PhysicalSize, SharedString, VecModel,
    platform::{
        Platform, WindowAdapter, WindowEvent,
        software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType},
    },
};
use spike_common::{Model, Painter, Rgba, Surf, Theme, palette};

slint::include_modules!();

/// Same font files as the own renderer (used with SPIKE_MIN_FONTS=1).
const FONT_FILES: &[&str] = &[
    "/usr/share/fonts/TTF/JetBrainsMonoNerdFont-Regular.ttf",
    "/usr/share/fonts/TTF/JetBrainsMonoNerdFont-Bold.ttf",
    "/usr/share/fonts/Adwaita/AdwaitaSans-Regular.ttf",
];

thread_local! {
    static LAST_WINDOW: RefCell<Option<Rc<MinimalSoftwareWindow>>> = const { RefCell::new(None) };
}

struct SpikePlatform {
    start: Instant,
}

impl Platform for SpikePlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        let w = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        LAST_WINDOW.with(|l| *l.borrow_mut() = Some(w.clone()));
        Ok(w)
    }
    fn duration_since_start(&self) -> std::time::Duration {
        self.start.elapsed()
    }
}

fn take_window() -> Rc<MinimalSoftwareWindow> {
    LAST_WINDOW.with(|l| l.borrow_mut().take()).expect("window adapter")
}

fn col(c: Rgba) -> slint::Color {
    slint::Color::from_argb_u8(c.3, c.0, c.1, c.2)
}

struct SlintPainter {
    strip: StripUi,
    strip_win: Rc<MinimalSoftwareWindow>,
    column: ColumnUi,
    column_win: Rc<MinimalSoftwareWindow>,
    theme: Option<Theme>,
}

impl SlintPainter {
    fn new() -> Self {
        if std::env::var_os("SPIKE_MIN_FONTS").is_some() {
            use slint::fontique_012::fontique;
            let mut c = fontique::Collection::new(fontique::CollectionOptions { system_fonts: false, ..Default::default() });
            for f in FONT_FILES {
                if let Ok(data) = std::fs::read(f) {
                    c.register_fonts(fontique::Blob::new(std::sync::Arc::new(data)), None);
                }
            }
            slint::fontique_012::set_shared_collection(c).expect("font collection");
        }
        slint::platform::set_platform(Box::new(SpikePlatform { start: Instant::now() })).expect("platform");
        let strip = StripUi::new().expect("strip");
        let strip_win = take_window();
        let column = ColumnUi::new().expect("column");
        let column_win = take_window();
        strip.show().ok();
        column.show().ok();
        SlintPainter { strip, strip_win, column, column_win, theme: None }
    }

    /// Theme tokens and static content; done once (and again if the theme changed).
    fn setup(&mut self, model: &Model, theme: Theme) {
        if self.theme == Some(theme) {
            return;
        }
        self.theme = Some(theme);
        let p = palette(theme);
        let label = |t: &str| -> SharedString { if p.label_upper { t.to_uppercase().into() } else { t.into() } };
        for t in [self.strip.global::<T>(), ] {
            apply(&t, &p);
        }
        apply(&self.column.global::<T>(), &p);

        let ws: Vec<Ws> = model
            .workspaces
            .iter()
            .map(|w| Ws { num: w.num.to_string().into(), name: w.name.into(), current: w.current, has: w.has_windows })
            .collect();
        self.strip.set_workspaces(ModelRc::new(VecModel::from(ws)));
        let meters: Vec<Meter> =
            model.meters.iter().map(|m| Meter { label: m.label.into(), value: m.value, hot: m.hot }).collect();
        self.strip.set_meters(ModelRc::new(VecModel::from(meters)));
        self.strip.set_battery(format!("{}%", model.battery).into());

        let needs: Vec<Need> = model
            .needs
            .iter()
            .map(|n| Need { icon: n.icon.into(), title: n.title.into(), detail: n.detail.into(), action: n.action.into() })
            .collect();
        self.column.set_needs(ModelRc::new(VecModel::from(needs)));
        let notifs: Vec<Notif> = model
            .notifs
            .iter()
            .map(|n| Notif { icon: n.icon.into(), title: n.title.into(), meta: label(n.meta), body: n.body.into(), old: n.old })
            .collect();
        self.column.set_notifs(ModelRc::new(VecModel::from(notifs)));
        self.column.set_needs_label(label("Needs you"));
        self.column.set_notifs_label(label("Notifications"));
    }
}

fn apply(t: &T, p: &spike_common::Palette) {
    t.set_surface(col(p.surface));
    t.set_surface_hi(col(p.surface_hi));
    t.set_line(col(p.line));
    t.set_line_strong(col(p.line_strong));
    t.set_text(col(p.text));
    t.set_muted(col(p.muted));
    t.set_faint(col(p.faint));
    t.set_accent(col(p.accent));
    t.set_on_accent(col(p.on_accent));
    t.set_active(col(p.active));
    t.set_warn(col(p.warn));
    t.set_radius(p.radius);
    t.set_pad(p.pad);
    t.set_font_ui(p.font_ui.into());
    t.set_font_num(p.font_num.into());
    t.set_ember(p.ember_forms);
}

impl Painter for SlintPainter {
    fn paint(&mut self, which: Surf, model: &Model, theme: Theme, w: u32, h: u32, scale: f64, rgba: &mut [u8]) {
        self.setup(model, theme);
        let win = match which {
            Surf::Strip => {
                self.strip.set_clock(model.clock.as_str().into());
                &self.strip_win
            }
            Surf::Column => &self.column_win,
        };
        win.dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: scale as f32 });
        win.set_size(PhysicalSize::new(w, h));
        slint::platform::update_timers_and_animations();
        win.request_redraw();
        let pixels: &mut [PremultipliedRgbaColor] = bytemuck::cast_slice_mut(rgba);
        win.draw_if_needed(|r| {
            r.render(pixels, w as usize);
        });
    }
}

fn main() {
    spike_common::run("slint", SlintPainter::new());
}
