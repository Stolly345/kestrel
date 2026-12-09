//! Frosted glass (Preferences › Appearance): the window goes see-through and the desktop shows
//! behind it, blurred by the compositor.
//!
//! The blur is asked for with the Wayland protocol ext-background-effect-v1, which COSMIC (its
//! Frosted Glass style) and KDE Plasma offer: Kestrel names the part of its surface that wants the
//! effect, the compositor draws it. How strong the blur is stays the desktop's setting. Without
//! the protocol (GNOME, X11) the window stays solid: see-through without blur is unreadable.
//!
//! The see-through part is CSS (`style-glass.css`, rules under `window.glass`).

use adw::prelude::*;
use gtk::{gdk, glib};
use gdk4_wayland::prelude::*;
use std::cell::RefCell;
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{wl_compositor::WlCompositor, wl_region::WlRegion, wl_registry::WlRegistry};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, delegate_noop};
use wayland_protocols::ext::background_effect::v1::client::{
    ext_background_effect_manager_v1::{Capability, Event, ExtBackgroundEffectManagerV1},
    ext_background_effect_surface_v1::ExtBackgroundEffectSurfaceV1,
};

/// libadwaita's window corner radius; a maximised, fullscreen or tiled window has square corners.
const RADIUS: i32 = 15;

#[derive(Default)]
struct State {
    /// The compositor said it can blur (it may offer the protocol and still not).
    blur: bool,
}

impl Dispatch<WlRegistry, GlobalListContents> for State {
    fn event(_: &mut Self, _: &WlRegistry, _: <WlRegistry as Proxy>::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}
impl Dispatch<ExtBackgroundEffectManagerV1, ()> for State {
    fn event(state: &mut Self, _: &ExtBackgroundEffectManagerV1, event: Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let Event::Capabilities { flags } = event {
            state.blur = flags.into_result().is_ok_and(|f| f.contains(Capability::Blur));
        }
    }
}
delegate_noop!(State: ignore WlCompositor);
delegate_noop!(State: ignore WlRegion);
delegate_noop!(State: ignore ExtBackgroundEffectSurfaceV1);

/// Kestrel's own handles on GDK's Wayland connection, with an event queue of their own so GDK's
/// events are left for GDK.
struct Wayland {
    conn: Connection,
    queue: EventQueue<State>,
    state: State,
    manager: ExtBackgroundEffectManagerV1,
    compositor: WlCompositor,
}

struct Glazed {
    window: glib::WeakRef<adw::ApplicationWindow>,
    /// The effect object of the window's current surface; a surface can have only one, ever.
    effect: RefCell<Option<ExtBackgroundEffectSurfaceV1>>,
}

thread_local! {
    static WAYLAND: RefCell<Option<Option<Wayland>>> = const { RefCell::new(None) };
    static WINDOWS: RefCell<Vec<std::rc::Rc<Glazed>>> = const { RefCell::new(Vec::new()) };
}

fn connect() -> Option<Wayland> {
    let display = gdk::Display::default()?.downcast::<gdk4_wayland::WaylandDisplay>().ok()?;
    let conn = Connection::from_backend(display.wl_display()?.backend().upgrade()?);
    let (globals, mut queue) = registry_queue_init::<State>(&conn).ok()?;
    let qh = queue.handle();
    let manager = globals.bind::<ExtBackgroundEffectManagerV1, _, _>(&qh, 1..=1, ()).ok()?;
    let compositor = globals.bind::<WlCompositor, _, _>(&qh, 1..=4, ()).ok()?;
    let mut state = State::default();
    // the capabilities arrive right after the bind
    queue.roundtrip(&mut state).ok()?;
    Some(Wayland {
        conn,
        queue,
        state,
        manager,
        compositor,
    })
}

fn with_wayland<R>(f: impl FnOnce(&mut Wayland) -> R) -> Option<R> {
    WAYLAND.with(|w| {
        let mut w = w.borrow_mut();
        let way = w.get_or_insert_with(connect).as_mut()?;
        // the compositor may take the blur away or give it back (capabilities change live)
        let _ = way.queue.dispatch_pending(&mut way.state);
        Some(f(way))
    })
}

/// Can this desktop blur behind a window?
pub fn supported() -> bool {
    with_wayland(|w| w.state.blur).unwrap_or(false)
}

/// Rectangles covering a `w`×`h` box at (`x`, `y`) with corners rounded by `r`: one per pixel row
/// through the corners (a Wayland region is made of rectangles), one for everything between.
fn rounded(x: i32, y: i32, w: i32, h: i32, r: i32) -> Vec<(i32, i32, i32, i32)> {
    let r = r.min(w / 2).min(h / 2).max(0);
    let mut rects = Vec::with_capacity(2 * r as usize + 1);
    for row in 0..r {
        // how far the circle's edge is from the box's side on this row, at the row's middle
        let dy = r as f64 - row as f64 - 0.5;
        let inset = (r as f64 - (r as f64 * r as f64 - dy * dy).sqrt()).round() as i32;
        rects.push((x + inset, y + row, w - 2 * inset, 1));
        rects.push((x + inset, y + h - 1 - row, w - 2 * inset, 1));
    }
    if h > 2 * r {
        rects.push((x, y + r, w, h - 2 * r));
    }
    rects
}

fn cosmic() -> bool {
    std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|d| d.split(':').any(|p| p.eq_ignore_ascii_case("cosmic")))
}

/// Give the window its blur (or take it away), to match the preference and the window's shape now.
fn update(g: &Glazed) {
    let Some(window) = g.window.upgrade() else { return };
    let on = crate::prefs::get().glass && supported();
    if on {
        window.add_css_class("glass");
    } else {
        window.remove_css_class("glass");
    }
    let Some(surface) = window.surface() else { return };
    let Some(wl_surface) = surface.downcast_ref::<gdk4_wayland::WaylandSurface>().and_then(|s| s.wl_surface()) else {
        return;
    };
    if !on && g.effect.borrow().is_none() {
        return;
    }
    with_wayland(|way| {
        let qh = way.queue.handle();
        let mut effect = g.effect.borrow_mut();
        let effect = effect.get_or_insert_with(|| way.manager.get_background_effect(&wl_surface, &qh, ()));
        if on {
            // the surface is bigger than the window: it carries the shadow too, so the window
            // starts a little way in. cosmic-comp (0.1, Dec 2026) places the region from the
            // window's corner instead of the surface's, against the protocol's wording: with the
            // offset the blur sat 20 px down and right of the window there.
            let (x, y) = if cosmic() { (0.0, 0.0) } else { window.surface_transform() };
            let square = window.is_maximized()
                || window.is_fullscreen()
                || surface.downcast_ref::<gdk::Toplevel>().is_some_and(|t| t.state().contains(gdk::ToplevelState::TILED));
            let region = way.compositor.create_region(&qh, ());
            for (rx, ry, rw, rh) in rounded(x.round() as i32, y.round() as i32, window.width(), window.height(), if square { 0 } else { RADIUS }) {
                region.add(rx, ry, rw, rh);
            }
            effect.set_blur_region(Some(&region));
            region.destroy();
        } else {
            effect.set_blur_region(None);
        }
        let _ = way.conn.flush();
    });
    // the region takes effect with the surface's next commit
    window.queue_draw();
}

/// Make a window follow the Frosted glass preference, for as long as it lives.
pub fn attach(window: &adw::ApplicationWindow) {
    let g = std::rc::Rc::new(Glazed {
        window: window.downgrade(),
        effect: RefCell::new(None),
    });
    WINDOWS.with(|w| {
        let mut w = w.borrow_mut();
        w.retain(|g| g.window.upgrade().is_some());
        w.push(g.clone());
    });
    // a surface exists from realize on; its size and state changes arrive as layout
    let g2 = g.clone();
    window.connect_realize(move |window| {
        if let Some(surface) = window.surface() {
            let g3 = g2.clone();
            surface.connect_layout(move |_, _, _| update(&g3));
        }
        update(&g2);
    });
    let g2 = g.clone();
    window.connect_unrealize(move |_| {
        // the surface goes, and its effect object with it
        if let Some(effect) = g2.effect.borrow_mut().take() {
            effect.destroy();
        }
    });
    let g2 = g.clone();
    window.connect_maximized_notify(move |_| update(&g2));
    update(&g);
}

/// The preference changed: every open window follows at once.
pub fn apply() {
    let windows: Vec<_> = WINDOWS.with(|w| w.borrow().clone());
    for g in &windows {
        update(g);
    }
}

#[cfg(test)]
mod tests {
    use super::rounded;

    #[test]
    fn rounded_region_covers_the_window_and_trims_its_corners() {
        let rects = rounded(20, 10, 400, 300, 15);
        // every rectangle stays inside the box
        assert!(rects.iter().all(|&(x, y, w, h)| x >= 20 && y >= 10 && x + w <= 420 && y + h <= 310 && w > 0 && h > 0));
        // rows don't overlap: the heights add up to the box's
        assert_eq!(rects.iter().map(|r| r.3).sum::<i32>(), 300);
        // the first row is the corner's narrowest, and both sides are trimmed alike
        let top = rects.iter().find(|r| r.1 == 10).unwrap();
        assert!(top.0 > 20 && top.0 - 20 == 420 - (top.0 + top.2));
        // square corners (maximised) are one rectangle
        assert_eq!(rounded(0, 0, 400, 300, 0), vec![(0, 0, 400, 300)]);
        // a radius bigger than the box is clamped, not negative widths
        assert!(rounded(0, 0, 10, 10, 15).iter().all(|r| r.2 > 0));
    }
}
