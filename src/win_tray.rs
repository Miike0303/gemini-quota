use crate::i18n::t;
use tray_icon::{
    menu::{Menu, MenuId, MenuItem, PredefinedMenuItem},
    Icon, TrayIcon, TrayIconBuilder,
};

pub const MENU_TOGGLE_ID: &str = "toggle_flyout";
pub const MENU_DOCK_ID: &str = "dock_flyout";
pub const MENU_SYNC_ID: &str = "sync_all";
pub const MENU_QUIT_ID: &str = "quit_app";

// Keep a reference to gemini.svg so changes to it trigger recompilation
const _GEMINI_SVG_SOURCE: &str = include_str!("../gemini.svg");

pub struct SystemTrayManager {
    pub _tray_icon: TrayIcon,
    items: [MenuItem; 4],
}

impl SystemTrayManager {
    pub fn new() -> Result<Self, String> {
        let menu = Menu::new();

        let item_toggle = MenuItem::with_id(
            MenuId::new(MENU_TOGGLE_ID),
            t("tray.toggle"),
            true,
            None,
        );
        let item_dock = MenuItem::with_id(
            MenuId::new(MENU_DOCK_ID),
            t("tray.dock"),
            true,
            None,
        );
        let item_sync = MenuItem::with_id(
            MenuId::new(MENU_SYNC_ID),
            t("tray.sync"),
            true,
            None,
        );
        let sep = PredefinedMenuItem::separator();
        let item_quit = MenuItem::with_id(MenuId::new(MENU_QUIT_ID), t("header.quit"), true, None);

        let _ = menu.append(&item_toggle);
        let _ = menu.append(&item_dock);
        let _ = menu.append(&item_sync);
        let _ = menu.append(&sep);
        let _ = menu.append(&item_quit);

        let icon = build_tray_icon()?;

        let tray_icon = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .with_tooltip(t("tray.tooltip"))
            .with_icon(icon)
            .build()
            .map_err(|e| crate::i18n::tf("tray.create_failed", &[("err", &e.to_string())]))?;

        Ok(Self {
            _tray_icon: tray_icon,
            items: [item_toggle, item_dock, item_sync, item_quit],
        })
    }

    /// Re-applies the current language to the menu and the tooltip.
    pub fn refresh_texts(&self) {
        let [toggle, dock, sync, quit] = &self.items;
        toggle.set_text(t("tray.toggle"));
        dock.set_text(t("tray.dock"));
        sync.set_text(t("tray.sync"));
        quit.set_text(t("header.quit"));
        let _ = self._tray_icon.set_tooltip(Some(t("tray.tooltip")));
    }
}

pub fn build_tray_icon() -> Result<Icon, String> {
    let rgba = generate_icon_rgba(32);
    Icon::from_rgba(rgba, 32, 32).map_err(|e| crate::i18n::tf("tray.icon_failed", &[("err", &e.to_string())]))
}

/// Rasterizes `gemini.svg` (viewBox 0 0 296 298) with its exact 4-point star mask
/// and Gaussian-blurred color layers (#3689FF, #F6C013, #FA4340, #14BB69) into an RGBA buffer.
pub fn generate_icon_rgba(target_size: u32) -> Vec<u8> {
    const W: usize = 148;
    const H: usize = 149;
    const SCALE: f32 = 0.5; // 148x149 is 0.5x of 296x298 for fast exact Gaussian blur

    let star_poly = build_gemini_star_polygon();
    let red_poly_1 = build_red_shape(194.0, 10.5, 172.0, 82.5, 65.5, 134.333, 22.5, 135.0, 144.0, -66.0);
    let red_poly_2 = build_red_shape(190.5, -12.5, 168.5, 59.5, 62.0, 111.333, 19.0, 112.0, 140.5, -89.0);
    let green_poly_1 = build_red_shape(194.5, 279.5, 172.5, 207.5, 66.0, 155.667, 23.0, 155.0, 144.5, 356.0);
    let green_poly_2 = build_red_shape(196.5, 320.5, 174.5, 248.5, 68.0, 196.667, 25.0, 196.0, 146.5, 397.0);

    // Rasterize each layer's alpha mask on the 148x149 grid (with padding for blur)
    let mut layer_b = vec![0.0f32; W * H];
    let mut layer_c = vec![0.0f32; W * H];
    let mut layer_d = vec![0.0f32; W * H];
    let mut layer_e = vec![0.0f32; W * H];
    let mut layer_f = vec![0.0f32; W * H];
    let mut layer_g = vec![0.0f32; W * H];
    let mut layer_h = vec![0.0f32; W * H];

    for y in 0..H {
        let sy = (y as f32 + 0.5) / SCALE;
        for x in 0..W {
            let sx = (x as f32 + 0.5) / SCALE;
            let idx = y * W + x;

            if in_ellipse(sx, sy, 163.0, 149.0, 196.0, 159.0) {
                layer_b[idx] = 1.0;
            }
            if in_ellipse(sx, sy, 33.5, 142.5, 68.5, 72.5) {
                layer_c[idx] = 1.0;
            }
            if in_ellipse(sx, sy, 19.5, 148.5, 68.5, 72.5) {
                layer_d[idx] = 1.0;
            }
            if point_in_poly(sx, sy, &red_poly_1) {
                layer_e[idx] = 1.0;
            }
            if point_in_poly(sx, sy, &red_poly_2) {
                layer_f[idx] = 1.0;
            }
            if point_in_poly(sx, sy, &green_poly_1) {
                layer_g[idx] = 1.0;
            }
            if point_in_poly(sx, sy, &green_poly_2) {
                layer_h[idx] = 1.0;
            }
        }
    }

    // Apply SVG feGaussianBlur (stdDeviation * SCALE)
    gaussian_blur_2d(&mut layer_b, W, H, 18.0 * SCALE);
    gaussian_blur_2d(&mut layer_c, W, H, 32.0 * SCALE);
    gaussian_blur_2d(&mut layer_d, W, H, 32.0 * SCALE);
    gaussian_blur_2d(&mut layer_e, W, H, 32.0 * SCALE);
    gaussian_blur_2d(&mut layer_f, W, H, 32.0 * SCALE);
    gaussian_blur_2d(&mut layer_g, W, H, 32.0 * SCALE);
    gaussian_blur_2d(&mut layer_h, W, H, 32.0 * SCALE);

    // Render to target_size x target_size with 4x4 supersampling of the star mask
    let size = target_size as usize;
    let mut out = vec![0u8; size * size * 4];

    let layers: [(&[f32], [f32; 3]); 7] = [
        (&layer_b, [54.0, 137.0, 255.0]),  // #3689FF
        (&layer_c, [246.0, 192.0, 19.0]),  // #F6C013
        (&layer_d, [246.0, 192.0, 19.0]),  // #F6C013
        (&layer_e, [250.0, 67.0, 64.0]),   // #FA4340
        (&layer_f, [250.0, 67.0, 64.0]),   // #FA4340
        (&layer_g, [20.0, 187.0, 105.0]),  // #14BB69
        (&layer_h, [20.0, 187.0, 105.0]),  // #14BB69
    ];

    for ty in 0..size {
        for tx in 0..size {
            // 4x4 MSAA for crisp antialiased star edges
            let mut mask_hits = 0;
            for sub_y in 0..4 {
                let sy = ((ty as f32 + (sub_y as f32 + 0.5) * 0.25) / size as f32) * 298.0;
                for sub_x in 0..4 {
                    let sx = ((tx as f32 + (sub_x as f32 + 0.5) * 0.25) / size as f32) * 296.0;
                    if point_in_poly(sx, sy, &star_poly) {
                        mask_hits += 1;
                    }
                }
            }

            if mask_hits == 0 {
                continue;
            }
            let mask_alpha = (mask_hits as f32) / 16.0;

            let center_sx = ((tx as f32 + 0.5) / size as f32) * 296.0;
            let center_sy = ((ty as f32 + 0.5) / size as f32) * 298.0;
            let gx = ((center_sx * SCALE) as usize).min(W - 1);
            let gy = ((center_sy * SCALE) as usize).min(H - 1);
            let g_idx = gy * W + gx;

            // Composite blurred SVG layers in exact order (Porter-Duff source-over)
            let mut r = 54.0f32;
            let mut g = 137.0f32;
            let mut b = 255.0f32;
            let mut a = 1.0f32;

            for (layer, col) in &layers {
                let src_a = layer[g_idx].clamp(0.0, 1.0);
                if src_a > 0.001 {
                    let out_a = src_a + a * (1.0 - src_a);
                    if out_a > 0.0 {
                        r = (col[0] * src_a + r * a * (1.0 - src_a)) / out_a;
                        g = (col[1] * src_a + g * a * (1.0 - src_a)) / out_a;
                        b = (col[2] * src_a + b * a * (1.0 - src_a)) / out_a;
                    }
                    a = out_a;
                }
            }

            let final_a = (a * mask_alpha).clamp(0.0, 1.0);
            let out_idx = (ty * size + tx) * 4;
            out[out_idx] = r.round().clamp(0.0, 255.0) as u8;
            out[out_idx + 1] = g.round().clamp(0.0, 255.0) as u8;
            out[out_idx + 2] = b.round().clamp(0.0, 255.0) as u8;
            out[out_idx + 3] = (final_a * 255.0).round().clamp(0.0, 255.0) as u8;
        }
    }

    out
}

fn in_ellipse(x: f32, y: f32, cx: f32, cy: f32, rx: f32, ry: f32) -> bool {
    let dx = (x - cx) / rx;
    let dy = (y - cy) / ry;
    dx * dx + dy * dy <= 1.0
}

#[allow(clippy::too_many_arguments)]
fn build_red_shape(
    x0: f32,
    y0: f32,
    cx1: f32,
    cy1: f32,
    cx2: f32,
    cy2: f32,
    x1: f32,
    y1: f32,
    x2: f32,
    y2: f32,
) -> Vec<(f32, f32)> {
    let mut pts = Vec::with_capacity(28);
    sample_cubic(&mut pts, (x0, y0), (cx1, cy1), (cx2, cy2), (x1, y1), 24);
    pts.push((x2, y2));
    pts
}

/// Samples the exact `<mask id="a">` path from `gemini.svg` into a polygon.
fn build_gemini_star_polygon() -> Vec<(f32, f32)> {
    let mut pts = Vec::with_capacity(220);

    // 1. Top tip cubic
    sample_cubic(
        &mut pts,
        (141.201, 4.886),
        (143.483, -1.284),
        (152.243, -1.185),
        (154.385, 5.034),
        10,
    );
    // 2. Line + Top-Right concave arc (R=184.004)
    sample_svg_arc_sweep0(&mut pts, (160.370, 22.404), (271.627, 135.453), 184.004, 36);
    // 3. Right tip cubic
    sample_cubic(
        &mut pts,
        (290.931, 142.450),
        (297.074, 144.677),
        (297.087, 153.360),
        (290.951, 155.605),
        10,
    );
    // 4. Line + Bottom-Right concave arc (R=184.001)
    sample_svg_arc_sweep0(&mut pts, (271.601, 162.687), (162.106, 272.072), 184.001, 36);
    // 5. Bottom tip cubic
    sample_cubic(
        &mut pts,
        (154.533, 292.701),
        (152.292, 298.806),
        (143.664, 298.822),
        (141.400, 292.726),
        10,
    );
    // 6. Line + Bottom-Left concave arc (R=184.0)
    sample_svg_arc_sweep0(&mut pts, (133.492, 271.430), (24.472, 162.772), 184.0, 36);
    // 7. Left tip cubic
    sample_cubic(
        &mut pts,
        (4.774, 155.533),
        (-1.328, 153.290),
        (-1.344, 144.666),
        (4.749, 142.401),
        10,
    );
    // 8. Line + Top-Left concave arc (R=183.998)
    sample_svg_arc_sweep0(&mut pts, (24.832, 134.934), (133.291, 26.280), 183.998, 36);

    pts
}

fn sample_cubic(
    pts: &mut Vec<(f32, f32)>,
    p0: (f32, f32),
    p1: (f32, f32),
    p2: (f32, f32),
    p3: (f32, f32),
    steps: usize,
) {
    for i in 0..=steps {
        let t = i as f32 / steps as f32;
        let u = 1.0 - t;
        let x = u * u * u * p0.0
            + 3.0 * u * u * t * p1.0
            + 3.0 * u * t * t * p2.0
            + t * t * t * p3.0;
        let y = u * u * u * p0.1
            + 3.0 * u * u * t * p1.1
            + 3.0 * u * t * t * p2.1
            + t * t * t * p3.1;
        pts.push((x, y));
    }
}

/// Samples an SVG circular arc with `large_arc_flag = 0` and `sweep_flag = 0` (concave star curve).
fn sample_svg_arc_sweep0(
    pts: &mut Vec<(f32, f32)>,
    p0: (f32, f32),
    p1: (f32, f32),
    r: f32,
    steps: usize,
) {
    let dx = p1.0 - p0.0;
    let dy = p1.1 - p0.1;
    let d = (dx * dx + dy * dy).sqrt();
    if d <= 1e-5 || d >= 2.0 * r {
        pts.push(p0);
        pts.push(p1);
        return;
    }

    let mx = 0.5 * (p0.0 + p1.0);
    let my = 0.5 * (p0.1 + p1.1);
    let h = (r * r - 0.25 * d * d).max(0.0).sqrt();
    // Normal pointing outward from center (since clockwise outer contour with sweep=0 curves inward)
    let nx = dy / d;
    let ny = -dx / d;
    let cx = mx + h * nx;
    let cy = my + h * ny;

    let a0 = (p0.1 - cy).atan2(p0.0 - cx);
    let mut a1 = (p1.1 - cy).atan2(p1.0 - cx);
    // sweep=0 means decreasing angle in screen coordinates
    if a1 > a0 {
        a1 -= std::f32::consts::TAU;
    }

    for i in 0..=steps {
        let t = i as f32 / steps as f32;
        let ang = a0 + (a1 - a0) * t;
        pts.push((cx + r * ang.cos(), cy + r * ang.sin()));
    }
}

fn point_in_poly(x: f32, y: f32, poly: &[(f32, f32)]) -> bool {
    let mut inside = false;
    let n = poly.len();
    if n < 3 {
        return false;
    }
    let mut j = n - 1;
    for i in 0..n {
        let (xi, yi) = poly[i];
        let (xj, yj) = poly[j];
        let intersect = ((yi > y) != (yj > y))
            && (x < (xj - xi) * (y - yi) / ((yj - yi) + 1e-12) + xi);
        if intersect {
            inside = !inside;
        }
        j = i;
    }
    inside
}

fn gaussian_blur_2d(buf: &mut [f32], w: usize, h: usize, sigma: f32) {
    let radius = (sigma * 2.5).ceil() as isize;
    if radius <= 0 {
        return;
    }
    let mut kernel = Vec::with_capacity((2 * radius + 1) as usize);
    let mut sum = 0.0f32;
    for r in -radius..=radius {
        let val = (-(r as f32 * r as f32) / (2.0 * sigma * sigma)).exp();
        kernel.push(val);
        sum += val;
    }
    for k in &mut kernel {
        *k /= sum;
    }

    let mut temp = vec![0.0f32; w * h];

    // Horizontal pass
    for y in 0..h {
        for x in 0..w {
            let mut acc = 0.0f32;
            for r in -radius..=radius {
                let ix = (x as isize + r).clamp(0, w as isize - 1) as usize;
                acc += buf[y * w + ix] * kernel[(r + radius) as usize];
            }
            temp[y * w + x] = acc;
        }
    }

    // Vertical pass
    for y in 0..h {
        for x in 0..w {
            let mut acc = 0.0f32;
            for r in -radius..=radius {
                let iy = (y as isize + r).clamp(0, h as isize - 1) as usize;
                acc += temp[iy * w + x] * kernel[(r + radius) as usize];
            }
            buf[y * w + x] = acc;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flyout_origin_stays_inside_a_150_percent_work_area() {
        // 2560x1440 monitor at 150% with a 72 px taskbar; window 430x650 points = 645x975 px.
        let work = WorkArea { left: 0, top: 0, right: 2560, bottom: 1368 };
        let (x, y) = flyout_origin(work, 645, 975, 16);
        assert_eq!((x, y), (1899, 377));
        assert!(x + 645 <= work.right && y + 975 <= work.bottom);
    }

    #[test]
    fn flyout_origin_clamps_a_window_larger_than_the_work_area() {
        let work = WorkArea { left: -2400, top: 327, right: 0, bottom: 1605 };
        assert_eq!(flyout_origin(work, 3000, 2000, 16), (-2400, 327));
    }
}

/// Window title, also used to find this process's main window handle.
pub const WINDOW_TITLE: &str = "Gemini Quota Monitor";

/// Physical-pixel desktop area not covered by the taskbar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkArea {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

/// Bottom-right flyout origin in physical pixels, clamped so the window never leaves the work area.
pub fn flyout_origin(work: WorkArea, win_w: i32, win_h: i32, margin: i32) -> (i32, i32) {
    let x = (work.right - win_w - margin).max(work.left);
    let y = (work.bottom - win_h - margin).max(work.top);
    (x, y)
}

/// Win32 window control. Positions are physical pixels end to end, so display scaling
/// (e.g. 150%) cannot push the flyout off-screen, and tray clicks act even while egui is idle.
#[cfg(target_os = "windows")]
mod native {
    use super::{flyout_origin, WorkArea, WINDOW_TITLE};
    use std::ptr::null_mut;
    use windows_sys::Win32::Foundation::{BOOL, HWND, LPARAM, RECT};
    use windows_sys::Win32::Graphics::Gdi::{MonitorFromWindow, MONITOR_DEFAULTTONULL};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId, IsIconic,
        IsWindowVisible, SetForegroundWindow, SetWindowPos, ShowWindow, SystemParametersInfoW,
        SPI_GETWORKAREA, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SW_HIDE, SW_RESTORE, SW_SHOW,
    };

    const MARGIN_PX: i32 = 16;

    /// Finds this process's top-level window titled [`WINDOW_TITLE`].
    pub fn find_own_window() -> Option<isize> {
        struct Search {
            pid: u32,
            found: isize,
        }
        unsafe extern "system" fn visit(hwnd: HWND, lparam: LPARAM) -> BOOL {
            let search = &mut *(lparam as *mut Search);
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, &mut pid);
            if pid != search.pid {
                return 1;
            }
            let mut buf = [0u16; 128];
            let len = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
            if len > 0 && String::from_utf16_lossy(&buf[..len as usize]) == WINDOW_TITLE {
                search.found = hwnd as isize;
                return 0;
            }
            1
        }
        let mut search = Search {
            pid: std::process::id(),
            found: 0,
        };
        unsafe {
            EnumWindows(Some(visit), &mut search as *mut Search as LPARAM);
        }
        (search.found != 0).then_some(search.found)
    }

    fn primary_work_area() -> Option<WorkArea> {
        let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        let ok = unsafe { SystemParametersInfoW(SPI_GETWORKAREA, 0, &mut r as *mut RECT as *mut _, 0) };
        (ok != 0 && r.right > r.left && r.bottom > r.top).then_some(WorkArea {
            left: r.left,
            top: r.top,
            right: r.right,
            bottom: r.bottom,
        })
    }

    /// Moves the window to the bottom-right corner of the primary work area.
    pub fn dock(hwnd: isize) {
        let hwnd = hwnd as HWND;
        let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        if unsafe { GetWindowRect(hwnd, &mut r) } == 0 {
            return;
        }
        if let Some(work) = primary_work_area() {
            let (x, y) = flyout_origin(work, r.right - r.left, r.bottom - r.top, MARGIN_PX);
            unsafe {
                SetWindowPos(hwnd, null_mut(), x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
            }
        }
    }

    pub fn is_shown(hwnd: isize) -> bool {
        let hwnd = hwnd as HWND;
        unsafe { IsWindowVisible(hwnd) != 0 && IsIconic(hwnd) == 0 }
    }

    /// Shows and focuses the window, re-docking it when it is not on any monitor.
    pub fn show(hwnd: isize) {
        let h = hwnd as HWND;
        unsafe {
            ShowWindow(h, if IsIconic(h) != 0 { SW_RESTORE } else { SW_SHOW });
            if MonitorFromWindow(h, MONITOR_DEFAULTTONULL).is_null() {
                dock(hwnd);
            }
            SetForegroundWindow(h);
        }
    }

    pub fn hide(hwnd: isize) {
        unsafe {
            ShowWindow(hwnd as HWND, SW_HIDE);
        }
    }

    pub fn toggle(hwnd: isize) {
        if is_shown(hwnd) {
            hide(hwnd);
        } else {
            show(hwnd);
        }
    }

    #[link(name = "dwmapi")]
    extern "system" {
        fn DwmSetWindowAttribute(
            hwnd: HWND,
            attribute: u32,
            value: *const core::ffi::c_void,
            size: u32,
        ) -> i32;
    }

    /// Asks DWM for Windows 11 rounded corners; older Windows ignores the request.
    pub fn round_corners(hwnd: isize) {
        const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
        const DWMWCP_ROUND: u32 = 2;
        unsafe {
            DwmSetWindowAttribute(
                hwnd as HWND,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &DWMWCP_ROUND as *const u32 as *const core::ffi::c_void,
                std::mem::size_of::<u32>() as u32,
            );
        }
    }
}

#[cfg(not(target_os = "windows"))]
mod native {
    pub fn find_own_window() -> Option<isize> {
        None
    }
    pub fn dock(_hwnd: isize) {}
    pub fn show(_hwnd: isize) {}
    pub fn hide(_hwnd: isize) {}
    pub fn toggle(_hwnd: isize) {}
    pub fn round_corners(_hwnd: isize) {}
}

pub use native::{dock, find_own_window, hide, round_corners, show, toggle};
