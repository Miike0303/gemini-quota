//! Design tokens (unslop dark graphite ramp) and pure view helpers.

use crate::i18n::{t, tf};
use crate::models::Account;
pub use eframe::egui::Color32;
use eframe::egui::{self, CornerRadius, FontFamily, FontId, Stroke, TextStyle};
use std::time::{Duration, Instant};

// Surfaces: one neutral ramp, depth from surface steps and hairlines, no shadows.
pub const BG_PAGE: Color32 = Color32::from_rgb(0x14, 0x14, 0x15);
pub const BG_CARD: Color32 = Color32::from_rgb(0x19, 0x19, 0x1b);
pub const BG_RAISED: Color32 = Color32::from_rgb(0x23, 0x23, 0x25);
pub const BG_HOVER: Color32 = Color32::from_rgb(0x2c, 0x2c, 0x2f);
pub const BG_TRACK: Color32 = Color32::from_rgb(0x2c, 0x2c, 0x2f);
/// Primary text at 8% opacity.
pub const HAIRLINE: Color32 = Color32::from_rgba_premultiplied(19, 19, 19, 20);

// Exactly three text roles.
pub const TEXT_PRIMARY: Color32 = Color32::from_rgb(0xed, 0xed, 0xed);
pub const TEXT_SECONDARY: Color32 = Color32::from_rgb(0xa1, 0xa1, 0xa6);
/// One step lighter than unslop's #85858b, which is only 4.28:1 on the raised (recommended) row.
pub const TEXT_MUTED: Color32 = Color32::from_rgb(0x8c, 0x8c, 0x92);

// One accent (the account to use now) plus semantic colors that only carry meaning.
pub const ACCENT: Color32 = Color32::from_rgb(0x4c, 0xc3, 0x8a);
pub const WARNING: Color32 = Color32::from_rgb(0xd9, 0x9b, 0x26);
pub const DANGER: Color32 = Color32::from_rgb(0xf0, 0x64, 0x64);
pub const BAR_NEUTRAL: Color32 = Color32::from_rgb(0x8a, 0x8a, 0x90);

// Type scale: three sizes, hierarchy from size and color.
pub const SIZE_META: f32 = 12.0;
pub const SIZE_BODY: f32 = 13.0;
pub const SIZE_TITLE: f32 = 15.0;

// 4-point spacing grid.
pub const SPACE_1: f32 = 4.0;
pub const SPACE_2: f32 = 8.0;
pub const SPACE_3: f32 = 12.0;

pub const RADIUS_CONTROL: u8 = 6;
pub const RADIUS_ROW: u8 = 8;
pub const RADIUS_WINDOW: u8 = 12;

const LOW_QUOTA_PCT: f32 = 30.0;
const CRITICAL_QUOTA_PCT: f32 = 15.0;

/// Bars stay neutral; color only means something: accent for the account to use, amber/red when low.
pub fn bar_fill(pct: f32, emphasized: bool) -> Color32 {
    if pct < CRITICAL_QUOTA_PCT {
        DANGER
    } else if pct < LOW_QUOTA_PCT {
        WARNING
    } else if emphasized {
        ACCENT
    } else {
        BAR_NEUTRAL
    }
}

/// Row title (email local part, or alias when there is no email) and a distinct alias, if any.
pub fn account_title(acc: &Account) -> (String, Option<String>) {
    let title = if acc.email.trim().is_empty() {
        acc.alias.trim().to_string()
    } else {
        acc.email.split('@').next().unwrap_or(&acc.email).to_string()
    };
    let alias = acc.alias.trim();
    let subtitle = (!alias.is_empty() && !alias.eq_ignore_ascii_case(&title)).then(|| alias.to_string());
    (title, subtitle)
}

pub fn format_since(secs: i64) -> String {
    if secs < 60 {
        t("time.updated_now")
    } else if secs < 3600 {
        tf("time.updated_min", &[("n", &(secs / 60).to_string())])
    } else {
        tf("time.updated_hour", &[("n", &(secs / 3600).to_string())])
    }
}

/// Compact duration: `45m`, `3h 21m`, `6d 22h` (never below `1m`).
pub fn format_duration(secs: i64) -> String {
    let days = secs / 86400;
    let hours = (secs % 86400) / 3600;
    let mins = (secs % 3600) / 60;
    if days > 0 {
        format!("{}d {}h", days, hours)
    } else if hours > 0 {
        format!("{}h {:02}m", hours, mins)
    } else {
        format!("{}m", mins.max(1))
    }
}

/// Compact token count: `950`, `12.3 k`, `1.24 M`.
pub fn format_tokens(n: u64) -> String {
    if n < 1_000 {
        n.to_string()
    } else if n < 1_000_000 {
        format!("{:.1} k", n as f64 / 1_000.0)
    } else {
        format!("{:.2} M", n as f64 / 1_000_000.0)
    }
}

/// Thousands separator for whole amounts: `3949` -> `3,949`.
fn group_thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// `US$ 0.42`, `US$ 12.30`, `US$ 1,234`.
pub fn format_usd(amount: f64) -> String {
    if amount >= 1_000.0 {
        format!("US$ {}", group_thousands(amount.round() as u64))
    } else {
        format!("US$ {:.2}", amount)
    }
}

/// `MXN 395`, `MXN 3,949`.
pub fn format_mxn(amount: f64) -> String {
    format!("MXN {}", group_thousands(amount.round() as u64))
}

pub fn account_count_label(n: usize) -> String {
    if n == 1 {
        t("accounts.one")
    } else {
        tf("accounts.many", &[("n", &n.to_string())])
    }
}

/// Two-step removal: the first click arms the row, a second click on the same row within
/// the window removes it. Anything else re-arms or lets it expire.
#[derive(Debug, Default)]
pub struct DeleteConfirm {
    pending: Option<(String, Instant)>,
}

impl DeleteConfirm {
    const WINDOW: Duration = Duration::from_secs(5);

    pub fn click(&mut self, id: &str, now: Instant) -> bool {
        if self.is_pending(id, now) {
            self.pending = None;
            return true;
        }
        self.pending = Some((id.to_string(), now));
        false
    }

    pub fn is_pending(&self, id: &str, now: Instant) -> bool {
        matches!(&self.pending, Some((pid, at)) if pid == id && now.duration_since(*at) <= Self::WINDOW)
    }
}

pub fn configure_theme(ctx: &egui::Context) {
    install_system_font(ctx);

    let mut v = egui::Visuals::dark();
    v.panel_fill = BG_PAGE;
    v.window_fill = BG_CARD;
    v.extreme_bg_color = BG_PAGE;
    v.faint_bg_color = BG_CARD;
    v.window_stroke = Stroke::new(1.0, HAIRLINE);
    v.window_corner_radius = CornerRadius::same(RADIUS_WINDOW);
    v.menu_corner_radius = CornerRadius::same(RADIUS_ROW);
    v.window_shadow = egui::epaint::Shadow::NONE;
    v.popup_shadow = egui::epaint::Shadow::NONE;
    v.selection.bg_fill = Color32::from_rgb(0x2a, 0x4a, 0x3a);
    v.selection.stroke = Stroke::new(1.0, TEXT_PRIMARY);

    let radius = CornerRadius::same(RADIUS_CONTROL);
    let w = &mut v.widgets;
    w.noninteractive.bg_fill = BG_CARD;
    w.noninteractive.weak_bg_fill = BG_CARD;
    w.noninteractive.bg_stroke = Stroke::new(1.0, HAIRLINE);
    w.noninteractive.fg_stroke = Stroke::new(1.0, TEXT_SECONDARY);
    w.inactive.bg_fill = BG_RAISED;
    w.inactive.weak_bg_fill = Color32::TRANSPARENT;
    w.inactive.bg_stroke = Stroke::NONE;
    w.inactive.fg_stroke = Stroke::new(1.0, TEXT_SECONDARY);
    w.hovered.bg_fill = BG_HOVER;
    w.hovered.weak_bg_fill = BG_RAISED;
    w.hovered.bg_stroke = Stroke::new(1.0, HAIRLINE);
    w.hovered.fg_stroke = Stroke::new(1.0, TEXT_PRIMARY);
    w.active.bg_fill = BG_HOVER;
    w.active.weak_bg_fill = BG_HOVER;
    w.active.bg_stroke = Stroke::new(1.0, HAIRLINE);
    w.active.fg_stroke = Stroke::new(1.0, TEXT_PRIMARY);
    w.open = w.hovered;
    for state in [&mut w.noninteractive, &mut w.inactive, &mut w.hovered, &mut w.active, &mut w.open] {
        state.corner_radius = radius;
        state.expansion = 0.0;
    }
    // egui follows the OS theme by default; pin dark so a light Windows theme cannot
    // swap in egui's light widget fills (e.g. #e6e6e6 buttons) under our dark tokens.
    ctx.set_theme(egui::ThemePreference::Dark);
    ctx.set_visuals_of(egui::Theme::Dark, v);

    ctx.all_styles_mut(|s| {
        s.text_styles = [
            (TextStyle::Small, FontId::proportional(SIZE_META)),
            (TextStyle::Body, FontId::proportional(SIZE_BODY)),
            (TextStyle::Button, FontId::proportional(SIZE_BODY)),
            (TextStyle::Heading, FontId::proportional(SIZE_TITLE)),
            (TextStyle::Monospace, FontId::monospace(SIZE_META)),
        ]
        .into();
        s.spacing.item_spacing = egui::vec2(SPACE_2, SPACE_1);
        s.spacing.button_padding = egui::vec2(SPACE_2, SPACE_1);
        s.spacing.menu_margin = egui::Margin::same(SPACE_1 as i8);
        s.spacing.window_margin = egui::Margin::same(16);
    });
}

/// Uses Segoe UI (the Windows UI font) when present; egui's bundled fonts stay as fallback.
fn install_system_font(ctx: &egui::Context) {
    let Some(windir) = std::env::var_os("WINDIR") else {
        return;
    };
    let path = std::path::Path::new(&windir).join("Fonts").join("segoeui.ttf");
    let Ok(bytes) = std::fs::read(path) else {
        return;
    };
    let mut fonts = egui::FontDefinitions::default();
    fonts.font_data.insert(
        "segoe-ui".to_owned(),
        std::sync::Arc::new(egui::FontData::from_owned(bytes)),
    );
    fonts
        .families
        .entry(FontFamily::Proportional)
        .or_default()
        .insert(0, "segoe-ui".to_owned());
    ctx.set_fonts(fonts);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::Account;
    use std::time::{Duration, Instant};

    #[test]
    fn formats_tokens_and_money() {
        assert_eq!(format_tokens(950), "950");
        assert_eq!(format_tokens(12_345), "12.3 k");
        assert_eq!(format_tokens(1_240_000), "1.24 M");
        assert_eq!(format_usd(0.4249), "US$ 0.42");
        assert_eq!(format_usd(12.3), "US$ 12.30");
        assert_eq!(format_usd(1234.4), "US$ 1,234");
        assert_eq!(format_mxn(395.0), "MXN 395");
        assert_eq!(format_mxn(3949.0), "MXN 3,949");
        assert_eq!(format_mxn(1_234_567.0), "MXN 1,234,567");
    }

    fn luminance(c: Color32) -> f64 {
        let lin = |v: u8| {
            let v = v as f64 / 255.0;
            if v <= 0.03928 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * lin(c.r()) + 0.7152 * lin(c.g()) + 0.0722 * lin(c.b())
    }

    fn contrast(a: Color32, b: Color32) -> f64 {
        let (la, lb) = (luminance(a), luminance(b));
        (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
    }

    #[test]
    fn every_text_color_meets_wcag_aa_on_every_surface() {
        for (name, fg) in [
            ("primary", TEXT_PRIMARY),
            ("secondary", TEXT_SECONDARY),
            ("muted", TEXT_MUTED),
            ("accent", ACCENT),
            ("danger", DANGER),
        ] {
            for (surface, bg) in [("page", BG_PAGE), ("card", BG_CARD), ("raised", BG_RAISED)] {
                let ratio = contrast(fg, bg);
                assert!(ratio >= 4.5, "{name} on {surface} is {ratio:.2}:1");
            }
        }
    }

    #[test]
    fn bars_are_neutral_until_quota_runs_low() {
        assert_eq!(bar_fill(80.0, false), BAR_NEUTRAL);
        assert_eq!(bar_fill(80.0, true), ACCENT);
        assert_eq!(bar_fill(29.0, true), WARNING);
        assert_eq!(bar_fill(14.0, false), DANGER);
    }

    fn account(email: &str, alias: &str) -> Account {
        Account::new_manual(alias.into(), email.into(), "AI Pro".into(), 100.0, None, 100.0, None)
    }

    #[test]
    fn account_title_uses_the_email_local_part_and_a_distinct_alias() {
        assert_eq!(
            account_title(&account("ana.dev@example.com", "Ana")),
            ("ana.dev".to_string(), Some("Ana".to_string()))
        );
        assert_eq!(account_title(&account("ana@example.com", "Ana")), ("ana".to_string(), None));
        assert_eq!(account_title(&account("", "Cuenta 3")), ("Cuenta 3".to_string(), None));
    }

    #[test]
    fn last_sync_is_described_in_plain_words_in_each_language() {
        crate::i18n::with_language("es", || {
            assert_eq!(format_since(20), "Actualizado ahora");
            assert_eq!(format_since(150), "Actualizado hace 2 min");
            assert_eq!(format_since(7300), "Actualizado hace 2 h");
        });
        crate::i18n::with_language("en", || {
            assert_eq!(format_since(20), "Updated just now");
            assert_eq!(format_since(150), "Updated 2 min ago");
            assert_eq!(format_since(7300), "Updated 2 h ago");
        });
    }

    #[test]
    fn durations_are_compact() {
        assert_eq!(format_duration(20), "1m");
        assert_eq!(format_duration(45 * 60), "45m");
        assert_eq!(format_duration(2 * 3600 + 5 * 60), "2h 05m");
        assert_eq!(format_duration(6 * 86400 + 22 * 3600 + 59 * 60), "6d 22h");
    }

    #[test]
    fn removing_an_account_needs_a_second_click_on_the_same_row() {
        let t0 = Instant::now();
        let mut confirm = DeleteConfirm::default();
        assert!(!confirm.click("a", t0));
        assert!(confirm.is_pending("a", t0 + Duration::from_secs(1)));
        assert!(confirm.click("a", t0 + Duration::from_secs(2)));
        assert!(!confirm.is_pending("a", t0 + Duration::from_secs(2)));
    }

    #[test]
    fn delete_confirmation_expires_and_does_not_carry_over_to_another_row() {
        let t0 = Instant::now();
        let mut confirm = DeleteConfirm::default();
        confirm.click("a", t0);
        assert!(!confirm.click("b", t0 + Duration::from_secs(1)));
        assert!(!confirm.is_pending("a", t0 + Duration::from_secs(1)));
        assert!(!confirm.click("b", t0 + Duration::from_secs(10)));
        assert!(!confirm.is_pending("b", t0 + Duration::from_secs(16)));
    }
}
