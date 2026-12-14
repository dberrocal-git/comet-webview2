//! Native child-WebView positioning and toolbar animation.
//!
//! Rust owns the actual bounds and timing; toolbar JS requests reveal/hide and
//! receives layout flags for presentation. Heights here are logical pixels;
//! `ui::layout` converts them to physical pixels using the window's current DPI.

use super::App;
use crate::ui;
use std::time::{Duration, Instant};
use windows::Win32::UI::WindowsAndMessaging::{HWND_TOP, SWP_NOACTIVATE, SWP_NOSIZE, SetWindowPos};
use wry::WebViewExtWindows;

// Match the control row's transform in toolbar.html.
const TOOLBAR_ANIMATION: Duration = Duration::from_millis(200);

/// Interpolates visible toolbar height, including reversals partway through.
pub(super) struct ToolbarAnimation {
    from: f64,
    to: f64,
    started: Instant,
}
impl ToolbarAnimation {
    /// Smoothstep starts and stops at rest in either direction.
    fn sample(&self, now: Instant) -> (f64, bool) {
        let progress = (now.saturating_duration_since(self.started).as_secs_f64()
            / TOOLBAR_ANIMATION.as_secs_f64())
        .clamp(0., 1.);
        let eased = progress * progress * (3. - 2. * progress);
        (self.from + (self.to - self.from) * eased, progress >= 1.)
    }
}

impl App {
    pub(super) fn auto_hide_toolbar(&self) -> bool {
        !self.manager_visible && !self.preferences.settings.toolbar_pinned
    }
    /// Window, DPI and pin changes may resize all three viewports.
    pub(super) fn resize(&mut self) {
        self.update_toolbar_target();
        let (bar, body) = ui::layout(&self.window, self.toolbar_height, self.auto_hide_toolbar());
        let _ = self.toolbar.set_bounds(bar);
        let _ = self.manager.set_bounds(body);
        if let Some(viewer) = &self.remote {
            let _ = viewer.view.set_bounds(body);
        }
        self.publish_toolbar_layout();
    }

    /// A temporary reveal never changes the remote page's viewport.
    pub(super) fn reveal_toolbar(&mut self, visible: bool) {
        if self.auto_hide_toolbar() && self.toolbar_revealed != visible {
            self.toolbar_revealed = visible;
            self.update_toolbar_target();
            self.position_toolbar();
            self.publish_toolbar_layout();
        }
    }

    fn update_toolbar_target(&mut self) {
        let auto_hide = self.auto_hide_toolbar();
        let target = if auto_hide && !self.toolbar_revealed {
            ui::COLLAPSED_TOOLBAR_HEIGHT
        } else {
            ui::TOOLBAR_HEIGHT
        };
        let now = Instant::now();
        // Sample before changing direction to avoid jumping to the old endpoint.
        self.advance_toolbar(now);
        let current_target = self
            .toolbar_animation
            .as_ref()
            .map(|animation| animation.to)
            .unwrap_or(self.toolbar_height);
        if (target - current_target).abs() > f64::EPSILON {
            if !self.manager_visible && animations_enabled() {
                self.toolbar_animation = Some(ToolbarAnimation {
                    from: self.toolbar_height,
                    to: target,
                    started: now,
                });
            } else {
                self.toolbar_height = target;
                self.toolbar_animation = None;
            }
        }
    }

    fn publish_toolbar_layout(&self) {
        let auto_hide = self.auto_hide_toolbar();
        let state = serde_json::json!({
            "autoHide": auto_hide,
            "collapsed": auto_hide && !self.toolbar_revealed,
            "animate": self.toolbar_animation.is_some(),
            "pinned": self.preferences.settings.toolbar_pinned,
            "fullscreen": self.window.fullscreen().is_some(),
        });
        let _ = self
            .toolbar
            .evaluate_script(&format!("window.cometToolbar?.layout({state})"));
    }
    fn advance_toolbar(&mut self, now: Instant) -> bool {
        if let Some(animation) = &self.toolbar_animation {
            let (height, finished) = animation.sample(now);
            self.toolbar_height = height;
            if finished {
                self.toolbar_animation = None;
            }
            return finished;
        }
        false
    }
    /// Advance from MainEventsCleared without creating a separate animation task.
    pub(super) fn animate_toolbar(&mut self) {
        if self.toolbar_animation.is_none() {
            return;
        }
        let scale = self.window.scale_factor();
        let previous = (self.toolbar_height * scale).round();
        let finished = self.advance_toolbar(Instant::now());
        if previous != (self.toolbar_height * scale).round() {
            self.position_toolbar();
        }
        if finished {
            self.publish_toolbar_layout();
        }
    }

    /// Move only the fixed-size toolbar HWND. Wry places new viewers above it,
    /// so restore sibling order after showing a viewer without taking focus.
    pub(super) fn position_toolbar(&self) {
        let (bar, _) = ui::layout(&self.window, self.toolbar_height, self.auto_hide_toolbar());
        let top = bar
            .position
            .to_physical::<i32>(self.window.scale_factor())
            .y;
        // The toolbar owns this child HWND for the lifetime of the call.
        unsafe {
            let _ = SetWindowPos(
                self.toolbar.hwnd(),
                Some(HWND_TOP),
                0,
                top,
                0,
                0,
                SWP_NOACTIVATE | SWP_NOSIZE,
            );
        }
    }
}

/// Respect Windows' client-area animation setting; retain the default on failure.
/// The HTML/CSS interfaces separately honor `prefers-reduced-motion`.
pub(super) fn animations_enabled() -> bool {
    use windows::{
        Win32::UI::WindowsAndMessaging::{
            SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
        },
        core::BOOL,
    };
    let mut enabled = BOOL(1);
    // SPI_GETCLIENTAREAANIMATION writes a BOOL into the live, correctly sized value.
    unsafe {
        let _ = SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some((&mut enabled as *mut BOOL).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        );
    }
    enabled.as_bool()
}

#[cfg(test)]
mod toolbar_animation_tests {
    use super::*;
    use crate::ui::{COLLAPSED_TOOLBAR_HEIGHT, TOOLBAR_HEIGHT};

    #[test]
    fn animation_reaches_both_ends_and_reversal_starts_at_current_height() {
        let start = Instant::now();
        let hide = ToolbarAnimation {
            from: TOOLBAR_HEIGHT,
            to: COLLAPSED_TOOLBAR_HEIGHT,
            started: start,
        };
        assert_eq!(hide.sample(start), (TOOLBAR_HEIGHT, false));
        let midway = hide.sample(start + TOOLBAR_ANIMATION / 2).0;
        assert_eq!(midway, (TOOLBAR_HEIGHT + COLLAPSED_TOOLBAR_HEIGHT) / 2.);
        let first = hide.sample(start + TOOLBAR_ANIMATION / 4).0;
        let last = hide.sample(start + TOOLBAR_ANIMATION * 3 / 4).0;
        assert!(TOOLBAR_HEIGHT - first < first - midway);
        assert!(last - COLLAPSED_TOOLBAR_HEIGHT < midway - last);
        assert_eq!(
            hide.sample(start + TOOLBAR_ANIMATION),
            (COLLAPSED_TOOLBAR_HEIGHT, true)
        );
        let reveal = ToolbarAnimation {
            from: midway,
            to: TOOLBAR_HEIGHT,
            started: start,
        };
        assert_eq!(reveal.sample(start), (midway, false));
        assert_eq!(
            reveal.sample(start + TOOLBAR_ANIMATION),
            (TOOLBAR_HEIGHT, true)
        );
    }
}
