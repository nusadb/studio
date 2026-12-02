//! Opening the main window in the middle of the screen.
//!
//! The windowing system would otherwise place a new window wherever it likes (Windows cascades
//! them from the top-left corner). The position has to be set before the window is created, or
//! the window would appear in one place and then jump. Slint creates its window when the event
//! loop resumes, right after its custom application handler hears about it, so that handler
//! reads the screen's size and sets the position just in time.

use std::cell::RefCell;

use slint::ComponentHandle;
use slint::winit_030::winit::event_loop::ActiveEventLoop;
use slint::winit_030::{CustomApplicationHandler, EventResult};

use crate::ui::AppWindow;

/// The window's opening size in logical pixels (`preferred-width` / `preferred-height` in
/// `ui/app.slint`).
const OPENING: (f64, f64) = (1240.0, 700.0);

thread_local! {
    /// The window to place, until it has been placed.
    static PENDING: RefCell<Option<slint::Weak<AppWindow>>> = const { RefCell::new(None) };
}

/// Select the winit backend with the handler that centres the window. Call before the window
/// is created; if winit cannot be selected, Slint picks a backend as usual and the window
/// opens where the system puts it.
pub fn install() {
    let _ = slint::BackendSelector::new()
        .backend_name("winit".into())
        .with_winit_custom_application_handler(Centre)
        .select();
}

/// Centre `window` when the event loop starts.
pub fn centre(window: &AppWindow) {
    PENDING.with(|p| p.replace(Some(window.as_weak())));
}

struct Centre;

impl CustomApplicationHandler for Centre {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) -> EventResult {
        let Some(window) = PENDING
            .with(|p| p.borrow_mut().take())
            .and_then(|w| w.upgrade())
        else {
            return EventResult::Propagate;
        };
        let monitor = event_loop
            .primary_monitor()
            .or_else(|| event_loop.available_monitors().next());
        if let Some(monitor) = monitor {
            let scale = monitor.scale_factor();
            let screen = monitor.size();
            let origin = monitor.position();
            let (x, y) = centred(
                (origin.x, origin.y),
                (f64::from(screen.width), f64::from(screen.height)),
                (OPENING.0 * scale, OPENING.1 * scale),
            );
            window
                .window()
                .set_position(slint::PhysicalPosition::new(x, y));
        }
        EventResult::Propagate
    }
}

/// The top-left corner that centres a window of `size` on a screen at `origin` of `screen`
/// size (all physical pixels), never above or left of the screen.
#[allow(clippy::cast_possible_truncation)]
fn centred(origin: (i32, i32), screen: (f64, f64), size: (f64, f64)) -> (i32, i32) {
    let x = ((screen.0 - size.0) / 2.0).max(0.0).round() as i32;
    // A little above the middle: the taskbar or dock takes the bottom of the screen.
    let y = ((screen.1 - size.1) / 2.0 - screen.1 * 0.02)
        .max(0.0)
        .round() as i32;
    (origin.0 + x, origin.1 + y)
}

#[cfg(test)]
mod tests {
    use super::centred;

    #[test]
    fn centres_on_the_screen() {
        assert_eq!(
            centred((0, 0), (1920.0, 1080.0), (1240.0, 700.0)),
            (340, 168)
        );
        // A second monitor to the right.
        assert_eq!(
            centred((1920, 0), (1920.0, 1080.0), (1240.0, 700.0)).0,
            2260
        );
        // A window larger than the screen stays at its corner.
        assert_eq!(centred((0, 0), (1000.0, 600.0), (1240.0, 700.0)), (0, 0));
    }
}
