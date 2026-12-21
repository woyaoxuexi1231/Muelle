//! Keeps the AppBar work-area reservations in force after Windows rewrites
//! the desktop geometry (display-mode or DPI changes). Explorer can drop or
//! roll back those reservations while it rebuilds the desktop; the cached
//! AppBar positions would otherwise never be sent again because their
//! requested strips did not change.

use std::time::{Duration, Instant};

use muelle_shell::{
    appbar::{AppBar, Edge, work_area_respects},
    system::{monitor_at, primary_monitor},
};
use windows::Win32::Foundation::{POINT, RECT};

use super::{App, WORKAREA_MAX_ATTEMPTS, WORKAREA_RETRY_MS, rendering::dock_reservation};

fn strip_is_empty(edge: Edge, strip: RECT) -> bool {
    match edge {
        Edge::Top | Edge::Bottom => strip.bottom <= strip.top,
        Edge::Left | Edge::Right => strip.right <= strip.left,
    }
}

/// Whether the system work area still insets what this AppBar asked for.
fn appbar_holds_work_area(appbar: &AppBar) -> bool {
    let Some((edge, strip)) = appbar.reservation() else {
        return false;
    };
    if strip_is_empty(edge, strip) {
        return true;
    }
    let centre = POINT {
        x: (strip.left + strip.right) / 2,
        y: (strip.top + strip.bottom) / 2,
    };
    let Some(monitor) = monitor_at(centre) else {
        return true;
    };
    let work = RECT {
        left: monitor.work_left,
        top: monitor.work_top,
        right: monitor.work_right,
        bottom: monitor.work_bottom,
    };
    work_area_respects(edge, strip, work)
}

impl App {
    /// Allows an immediate work-area check after a display or taskbar event.
    pub(super) fn arm_work_area_retry(&mut self) {
        self.workarea_attempts_left = WORKAREA_MAX_ATTEMPTS;
        self.workarea_retry_at = None;
    }

    /// True when every AppBar strip we hold is still reflected in the
    /// corresponding monitor's work area.
    pub(super) fn work_area_reservations_held(&self) -> bool {
        self.appbar
            .as_ref()
            .is_none_or(appbar_holds_work_area)
            && self
                .menubar
                .as_ref()
                .is_none_or(|bar| bar.appbars().all(appbar_holds_work_area))
            && self
                .stage_edges
                .as_ref()
                .is_none_or(|edges| edges.appbars().all(appbar_holds_work_area))
    }

    /// Checks the work area and re-applies our AppBar strips when Explorer
    /// dropped them. Bounded retries with a short backoff avoid both a
    /// synchronous Explorer loop and a permanent stall if Explorer is busy.
    pub(super) fn check_work_area_reservations(&mut self) -> bool {
        if self.work_area_reservations_held() {
            self.workarea_attempts_left = WORKAREA_MAX_ATTEMPTS;
            self.workarea_retry_at = None;
            return false;
        }
        if self.workarea_attempts_left == 0 {
            return false;
        }
        let now = Instant::now();
        if self
            .workarea_retry_at
            .is_some_and(|next| now < next)
        {
            return false;
        }
        self.workarea_attempts_left -= 1;
        self.workarea_retry_at = Some(now + Duration::from_millis(WORKAREA_RETRY_MS));
        self.reapply_work_area_reservations();
        true
    }

    fn reapply_work_area_reservations(&mut self) {
        let reservation = self
            .stage
            .as_ref()
            .map(|stage| dock_reservation(&stage.key, stage.layout.height));
        if let Some(appbar) = &mut self.appbar {
            appbar.invalidate();
            if let Some(reservation) = reservation {
                appbar.reserve(
                    reservation.edge,
                    reservation.screen,
                    reservation.thickness,
                );
            }
        }
        if let Some(bar) = &mut self.menubar
            && let Err(error) = bar.reassert_appbars()
        {
            muelle_shell::log::line(&format!("reserva de la barra superior: {error:#}"));
        }
        if let Some(edges) = &mut self.stage_edges
            && let Some(monitor) = primary_monitor()
        {
            edges.reassert(monitor.screen, monitor.scale);
        }
        self.three_panel.invalidate();
        self.three_panel.tick(self.fullscreen);
    }
}