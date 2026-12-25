//! What a kind of surface does. The module a surface belongs to says it once, in a `Surface`; [`Role::surface`] names it, and
//! `app` and `ui` ask it instead of listing every role themselves. A new surface: a [`Role`], its `Surface` in its own file, its
//! line in [`Role::surface`] (the compiler asks for it).

use crate::app::{App, Input, Role};

/// The pointer's shape while it is over a surface (clickable spots still turn it into a hand).
#[derive(Clone, Copy, PartialEq)]
pub enum Cursor {
    Arrow,
    Cross,
    None,
}

pub struct Surface {
    /// Draws it again: a configure, another scale, an image pool that was busy.
    pub draw: fn(&mut App, &Role),
    /// The pointer on it: enter, leave, motion, buttons, wheel. Keys go through `ui::key`, they aren't bound to a surface.
    pub pointer: fn(&mut App, &Input),
    /// The compositor took it away (its monitor went, a window was closed).
    pub closed: fn(&mut App, &Role),
    /// Images arrived: called once for all surfaces of the kind.
    pub images: fn(&mut App),
    /// A window (xdg toplevel) instead of a layer surface.
    pub window: bool,
    /// Gets the pointer's motion with its own coordinates also beyond its edge, never handed on to the surface there.
    pub grabs: bool,
    pub cursor: Cursor,
}

/// Shows something and takes no input.
pub const SILENT: Surface = Surface {
    draw: |_, _| {},
    pointer: |_, _| {},
    closed: |_, _| {},
    images: |_| {},
    window: false,
    grabs: false,
    cursor: Cursor::Arrow,
};

impl Role {
    pub fn surface(&self) -> &'static Surface {
        match self {
            Role::Osd => &crate::app::OSD,
            Role::Panel => &crate::panel::PANEL,
            Role::Catcher => &crate::panel::CATCHER,
            Role::Empty(_) => &crate::panel::empty::SURFACE,
            Role::Page(_) => &crate::pages::SURFACE,
            Role::Toast => &crate::ui::TOAST,
            Role::Background(_) => &crate::background::SURFACE,
            Role::Corner(..) => &crate::corners::SURFACE,
            Role::FrameList(_) => &crate::frame::SURFACE,
            Role::DualTag(_) | Role::DualDrop(_) => &crate::dualview::SURFACE,
            Role::Pip(_) | Role::AppPip(_) => &crate::pip::SURFACE,
            Role::PipDrop(_) => &crate::pip::DROP,
            Role::Saver(_) => &crate::saver::SURFACE,
            Role::FileChooser(_) => &crate::filechooser::SURFACE,
            Role::NoteEdit(_) => &crate::appinfo::note::SURFACE,
            Role::Keep(_) => &crate::monitors::KEEP,
            Role::Approve(_) => &crate::approve::SURFACE,
            Role::BrowserAddr(_) => &crate::browser::addr::POPUP,
            Role::AddrCatcher(_) => &crate::browser::addr::CATCHER,
            Role::Capture(_) => &crate::capture::OVERLAY,
            Role::CapturePill => &crate::capture::PILL,
            Role::RecPill(_) => &crate::capture::video::PILL,
            Role::CamBubble(_) => &crate::capture::video::BUBBLE,
            Role::AgentPill(_) => &crate::capture::control::PILL,
            Role::AgentRing | Role::AgentTag => &crate::capture::control::MARK,
            Role::Preview(_) => &crate::capture::preview::SURFACE,
        }
    }
}

impl Input {
    /// The surface a pointer event is on (keys belong to none).
    pub fn role(&self) -> Option<&Role> {
        match self {
            Input::Enter(r) | Input::Leave(r) | Input::Motion(r, ..) | Input::Click(r, ..) | Input::RightClick(r, ..) | Input::Release(r, ..) | Input::Scroll(r, _) => Some(r),
            Input::Key(_) | Input::KeyboardLeave => None,
        }
    }
}

/// Images arrived: every kind that shows some draws again.
pub fn images_arrived(app: &mut App) {
    let mut kinds: Vec<&'static Surface> = Vec::new();
    for k in app.roles().iter().map(Role::surface) {
        if !kinds.iter().any(|o| std::ptr::eq(*o, k)) {
            kinds.push(k);
        }
    }
    for k in kinds {
        (k.images)(app);
    }
}
