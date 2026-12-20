//! All custom fork code lives in this folder. Upstream files only contain
//! small hooks into these modules so official updates stay easy to merge.
//! See `README.md` here for the module inventory and update checklist.

pub(crate) mod bluetooth_extra;
pub(crate) mod calendar;
pub(crate) mod menu_guard;
pub(crate) mod menubar_bottom;
pub(crate) mod sample;
pub(crate) mod screen_corners;
pub(crate) mod stage;
pub(crate) mod wifi;
pub(crate) mod window_corners;