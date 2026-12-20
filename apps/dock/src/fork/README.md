# Fork-only code (`apps/dock/src/fork/`)

All of the custom Muelle changes are collected here so upstream can be merged
without digging through large patches.

| File | Purpose |
| --- | --- |
| `window_corners.rs` | Full-screen stage frame, wallpaper sampling and rounded stage clipping |
| `stage.rs` | Three-zone layout constants and reserved edge AppBars |
| `screen_corners.rs` | Rounded physical screen-corner overlays |
| `menu_guard.rs` | One-shot tray context-menu z-order guard (runs only after right-click) |
| `menubar_bottom.rs` | Bottom-docked status bar input adapter and menu placement |
| `calendar.rs` | Self-drawn glass calendar flyout |
| `status_menus.rs` | Custom Wi-Fi list, control center and calendar panels |
| `menus_extra.rs` | Custom tray overflow popup |
| `wifi.rs` | Native WLAN list / connect / disconnect helpers |
| `bluetooth_extra.rs` | Radio state helpers for the control center |
| `sample.rs` | Per-row luma sampling for adaptive top-bar ink |
| `tray_fallback.rs` | Live taskbar PrintWindow tray-icon extraction |

## Upstream hooks

Upstream files keep only narrow integration points (module declarations and a
few calls into `crate::fork::*`), for example `main.rs`, `menubar/render.rs`,
`menubar/lifecycle.rs`, `app.rs`, `app/events.rs`, `app/visibility.rs`,
`tray.rs` and `scene.rs`. When updating from upstream:

1. `git fetch origin main`
2. `git merge origin/main`
3. Re-check the small hooks above if upstream touched the same lines.
4. Keep the merged version tagged `X.Y.Z+fork-main` in `Cargo.toml` and
   `Cargo.lock` (workspace crates).
5. Rebuild `muelle`, `muelle-hook` and `muelle-settings` (run `pnpm build` in
   `apps/settings` first) and install the release binaries.
