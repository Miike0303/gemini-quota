//! "Uso" view: presentational only. It renders a [`UsageReport`] built on the
//! usage worker thread and never reads files or mutates app state.

use crate::i18n::{self, t, tf};
use crate::monitor_log::{CHARS_PER_TOKEN, MONITOR_SUFFIX};
use crate::pricing::{AI_PRO, PRICE_SOURCES_CHECKED, ULTRA_PLANS};
use crate::ui_kit::*;
use crate::usage_report::{QuotaWindow, TokenTotals, UsageReport, EXHAUSTED_BELOW_PCT, MIN_PCT_FOR_CAPACITY};
use chrono::{DateTime, FixedOffset, Local, Utc};
use eframe::egui::{self, Align, Color32, Layout, RichText};

/// Windows listed at most, newest first.
const MAX_WINDOWS: usize = 30;

pub fn draw_usage(ui: &mut egui::Ui, report: Option<&UsageReport>, pro_accounts: usize, now: DateTime<Utc>) {
    let Some(report) = report else {
        ui.add_space(48.0);
        ui.vertical_centered(|ui| {
            ui.label(RichText::new(t("usage.loading")).size(SIZE_BODY).color(TEXT_SECONDARY));
        });
        return;
    };
    let offset = *Local::now().offset();

    ui.add_space(SPACE_1);
    section_title(ui, &t("usage.section_quota_now"));
    draw_quota_now(ui, report, pro_accounts, now);
    ui.add_space(SPACE_2);
    draw_plans(ui, pro_accounts);
    note(ui, &t("usage.prices_note"));

    divider(ui);
    section_title(ui, &t("usage.section_duration"));
    draw_durations(ui, report);

    divider(ui);
    section_title(ui, &t("usage.section_tokens"));
    draw_periods(ui, report);

    divider(ui);
    section_title(ui, &t("usage.section_accounts"));
    draw_accounts(ui, report);

    divider(ui);
    section_title(ui, &t("usage.section_models"));
    draw_models(ui, report);

    divider(ui);
    section_title(ui, &t("usage.section_windows"));
    draw_windows(ui, report, now, offset);

    divider(ui);
    draw_footnotes(ui, report, now, offset);
}

fn section_title(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text).size(SIZE_BODY).color(TEXT_PRIMARY));
    ui.add_space(SPACE_1);
}

fn note(ui: &mut egui::Ui, text: &str) {
    ui.add(egui::Label::new(RichText::new(text).size(SIZE_META).color(TEXT_MUTED)).wrap());
}

fn divider(ui: &mut egui::Ui) {
    ui.add_space(SPACE_3);
    let rect = ui.available_rect_before_wrap();
    ui.painter().hline(rect.x_range(), rect.top(), egui::Stroke::new(1.0, HAIRLINE));
    ui.add_space(SPACE_3);
}

fn cell(ui: &mut egui::Ui, text: impl Into<String>, color: Color32) {
    ui.label(RichText::new(text.into()).size(SIZE_META).color(color));
}

fn num_cell(ui: &mut egui::Ui, text: impl Into<String>, color: Color32) -> egui::Response {
    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
        ui.label(RichText::new(text.into()).size(SIZE_META).color(color))
    })
    .inner
}

fn header_cell(ui: &mut egui::Ui, text: &str, numeric: bool) -> egui::Response {
    if numeric {
        num_cell(ui, text, TEXT_MUTED)
    } else {
        ui.label(RichText::new(text).size(SIZE_META).color(TEXT_MUTED))
    }
}

fn grid(id: &str) -> egui::Grid {
    egui::Grid::new(id).num_columns(2).spacing([SPACE_3, SPACE_1]).min_col_width(0.0)
}

fn cost_text(totals: &TokenTotals) -> String {
    if totals.calls > 0 && totals.calls == totals.unpriced_calls {
        "—".to_string()
    } else {
        format_usd(totals.cost_usd)
    }
}

fn draw_quota_now(ui: &mut egui::Ui, report: &UsageReport, pro_accounts: usize, now: DateTime<Utc>) {
    let missing = tf("usage.missing_hover", &[("pct", &format!("{:.0}", MIN_PCT_FOR_CAPACITY))]);
    grid("usage_quota_now").show(ui, |ui| {
        for (label, bucket) in [(t("usage.weekly"), "gemini-weekly"), ("5 h".to_string(), "gemini-5h")] {
            cell(ui, &label, TEXT_SECONDARY);
            let used = report.current_quotas_used(bucket, now);
            num_cell(
                ui,
                tf("usage.used_of_pro", &[("used", &format!("{used:.2}")), ("pro", &pro_accounts.to_string())]),
                TEXT_PRIMARY,
            );
            match report.median_cost_per_full_quota(bucket) {
                Some(cost) => {
                    num_cell(ui, tf("usage.per_quota", &[("cost", &format_usd(cost))]), TEXT_SECONDARY)
                        .on_hover_text(t("usage.per_quota_hover"));
                }
                None => {
                    num_cell(ui, t("usage.not_enough_data"), TEXT_MUTED).on_hover_text(missing.as_str());
                }
            }
            ui.end_row();
        }
    });
    note(ui, &t("usage.quota_now_note"));
}

fn draw_durations(ui: &mut egui::Ui, report: &UsageReport) {
    grid("usage_durations").show(ui, |ui| {
        for (label, bucket) in [(t("usage.weekly"), "gemini-weekly"), ("5 h".to_string(), "gemini-5h")] {
            cell(ui, &label, TEXT_SECONDARY);
            match report.time_to_exhaust(bucket) {
                Some(stats) => {
                    num_cell(
                        ui,
                        tf("usage.average", &[("duration", &format_duration(stats.average.num_seconds()))]),
                        TEXT_PRIMARY,
                    );
                    let windows = if stats.windows == 1 {
                        t("usage.one_window")
                    } else {
                        tf("usage.many_windows", &[("n", &stats.windows.to_string())])
                    };
                    num_cell(
                        ui,
                        tf(
                            "usage.range",
                            &[
                                ("shortest", &format_duration(stats.shortest.num_seconds())),
                                ("longest", &format_duration(stats.longest.num_seconds())),
                                ("windows", &windows),
                            ],
                        ),
                        TEXT_SECONDARY,
                    )
                    .on_hover_text(t("usage.range_hover"));
                }
                None => {
                    num_cell(ui, t("usage.no_exhausted"), TEXT_MUTED);
                    cell(ui, "", TEXT_MUTED);
                }
            }
            ui.end_row();
        }
    });
    note(
        ui,
        &tf("usage.duration_note", &[("pct", &format!("{:.0}", EXHAUSTED_BELOW_PCT))]),
    );
}

fn draw_plans(ui: &mut egui::Ui, pro_accounts: usize) {
    let current_name = tf("usage.current_plan", &[("n", &pro_accounts.to_string()), ("plan", AI_PRO.name)]);
    let current_quotas = pro_accounts as f32 * AI_PRO.pro_quotas;
    let current_mxn = pro_accounts as f64 * AI_PRO.mxn_per_month;
    let current_usd = pro_accounts as f64 * AI_PRO.usd_per_month;
    let rows = std::iter::once((current_name, current_quotas, current_mxn, current_usd)).chain(
        ULTRA_PLANS
            .iter()
            .map(|p| (p.name.to_string(), p.pro_quotas, p.mxn_per_month, p.usd_per_month)),
    );

    grid("usage_plans").num_columns(4).show(ui, |ui| {
        header_cell(ui, &t("usage.col_plan"), false);
        header_cell(ui, &t("usage.col_pro_quotas"), true);
        header_cell(ui, &t("usage.col_per_month"), true);
        header_cell(ui, &t("usage.col_per_quota"), true);
        ui.end_row();
        for (name, quotas, mxn, usd) in rows {
            cell(ui, name, TEXT_SECONDARY);
            num_cell(ui, format!("{quotas:.0}"), TEXT_PRIMARY);
            num_cell(ui, format_mxn(mxn), TEXT_PRIMARY).on_hover_text(format!("US$ {usd:.2}"));
            let per_quota = if quotas > 0.0 { format_mxn(mxn / f64::from(quotas)) } else { "—".into() };
            num_cell(ui, per_quota, TEXT_SECONDARY);
            ui.end_row();
        }
    });
}

fn draw_periods(ui: &mut egui::Ui, report: &UsageReport) {
    grid("usage_periods").num_columns(6).show(ui, |ui| {
        header_cell(ui, &t("usage.col_period"), false);
        header_cell(ui, &t("usage.col_calls"), true);
        header_cell(ui, &t("usage.col_input"), true).on_hover_text(t("usage.col_input_hover"));
        header_cell(ui, &t("usage.col_cache"), true).on_hover_text(t("usage.col_cache_hover"));
        header_cell(ui, &t("usage.col_output"), true).on_hover_text(t("usage.col_output_hover"));
        header_cell(ui, &t("usage.col_cost"), true);
        ui.end_row();
        for period in &report.periods {
            let t = &period.totals;
            cell(ui, i18n::t(period.label_key), TEXT_SECONDARY);
            num_cell(ui, t.calls.to_string(), TEXT_PRIMARY);
            num_cell(ui, format_tokens(t.input_uncached), TEXT_PRIMARY);
            num_cell(ui, format_tokens(t.cached_input), TEXT_PRIMARY);
            num_cell(ui, format_tokens(t.output), TEXT_PRIMARY)
                .on_hover_text(tf("usage.thinking_hover", &[("tokens", &format_tokens(t.thinking))]));
            num_cell(ui, cost_text(t), TEXT_PRIMARY);
            ui.end_row();
        }
    });
}

/// Email local part, cut to `MAX_ACCOUNT_CHARS` so narrow columns never overflow.
const MAX_ACCOUNT_CHARS: usize = 16;

pub fn short_account(email: &str) -> String {
    let local = email.split('@').next().unwrap_or(email);
    if local.chars().count() <= MAX_ACCOUNT_CHARS {
        local.to_string()
    } else {
        let mut cut: String = local.chars().take(MAX_ACCOUNT_CHARS - 1).collect();
        cut.push('…');
        cut
    }
}

/// Column headers for `UsageReport::periods`, in the same order.
const PERIOD_SHORT: [&str; 4] = ["period.short_5h", "period.short_today", "period.short_7d", "period.short_month"];

fn totals_hover(t: &TokenTotals) -> String {
    tf(
        "usage.totals_hover",
        &[
            ("calls", &t.calls.to_string()),
            ("input", &format_tokens(t.input_uncached)),
            ("cache", &format_tokens(t.cached_input)),
            ("output", &format_tokens(t.output)),
        ],
    )
}

fn draw_accounts(ui: &mut egui::Ui, report: &UsageReport) {
    if report.accounts.is_empty() {
        note(ui, &t("usage.no_calls_periods"));
        return;
    }
    grid("usage_accounts").num_columns(1 + PERIOD_SHORT.len()).show(ui, |ui| {
        header_cell(ui, &t("usage.col_account"), false);
        for key in PERIOD_SHORT {
            header_cell(ui, &t(key), true);
        }
        ui.end_row();
        for row in &report.accounts {
            match &row.account {
                Some(email) => {
                    ui.label(RichText::new(short_account(email)).size(SIZE_META).color(TEXT_SECONDARY))
                        .on_hover_text(email.as_str());
                }
                None => {
                    ui.label(RichText::new(t("usage.no_account")).size(SIZE_META).color(TEXT_MUTED))
                        .on_hover_text(t("usage.no_account_hover"));
                }
            }
            for totals in row.periods.iter().take(PERIOD_SHORT.len()) {
                let text = if totals.calls == 0 { "—".to_string() } else { cost_text(totals) };
                let resp = num_cell(ui, text, TEXT_PRIMARY);
                if totals.calls > 0 {
                    resp.on_hover_text(totals_hover(totals));
                }
            }
            ui.end_row();
        }
    });
    note(ui, &t("usage.accounts_note"));
}

fn draw_models(ui: &mut egui::Ui, report: &UsageReport) {
    if report.models_month.is_empty() {
        note(ui, &t("usage.no_calls_month"));
        return;
    }
    grid("usage_models").num_columns(4).show(ui, |ui| {
        header_cell(ui, &t("usage.col_model"), false);
        header_cell(ui, &t("usage.col_calls"), true);
        header_cell(ui, &t("usage.col_tokens"), true).on_hover_text(t("usage.col_tokens_hover"));
        header_cell(ui, &t("usage.col_cost"), true);
        ui.end_row();
        for model in &report.models_month {
            let t = &model.totals;
            cell(ui, &model.model, TEXT_SECONDARY);
            num_cell(ui, t.calls.to_string(), TEXT_PRIMARY);
            num_cell(ui, format_tokens(t.input_total() + t.output), TEXT_PRIMARY);
            num_cell(ui, cost_text(t), TEXT_PRIMARY);
            ui.end_row();
        }
    });
}

/// `Gemini 5 h · hasta 15:00`, or with the date when the reset is not today.
pub fn window_caption(bucket: &str, end: DateTime<Utc>, now: DateTime<Utc>, offset: FixedOffset) -> String {
    let group = if bucket.starts_with("gemini") { t("pool.gemini") } else { t("pool.claude_gpt") };
    let span = if bucket.ends_with("weekly") { "7 d" } else { "5 h" };
    let local_end = end.with_timezone(&offset);
    let when = if local_end.date_naive() == now.with_timezone(&offset).date_naive() {
        local_end.format("%H:%M").to_string()
    } else {
        local_end.format("%d/%m %H:%M").to_string()
    };
    let verb = if end > now { t("usage.until") } else { t("usage.ended") };
    format!("{group} {span} · {verb} {when}")
}

fn draw_windows(ui: &mut egui::Ui, report: &UsageReport, now: DateTime<Utc>, offset: FixedOffset) {
    if report.windows.is_empty() {
        note(ui, &t("usage.no_history"));
        return;
    }
    for window in report.windows.iter().take(MAX_WINDOWS) {
        draw_window_row(ui, window, now, offset);
        ui.add_space(SPACE_2);
    }
}

fn draw_window_row(ui: &mut egui::Ui, w: &QuotaWindow, now: DateTime<Utc>, offset: FixedOffset) {
    let current = w.is_current(now);
    let account = short_account(&w.account);
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(account)
                .size(SIZE_BODY)
                .color(if current { TEXT_PRIMARY } else { TEXT_SECONDARY }),
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let cost = if w.fully_tracked { cost_text(&w.totals) } else { "—".to_string() };
            let cost_label = ui.label(RichText::new(cost).size(SIZE_META).color(TEXT_PRIMARY));
            if !w.fully_tracked {
                cost_label.on_hover_text(t("usage.not_tracked_hover"));
            }
            ui.label(
                RichText::new(tf("usage.pct_used", &[("pct", &format!("{:.0}", w.consumed_pct))]))
                    .size(SIZE_META)
                    .color(TEXT_SECONDARY),
            );
        });
    });
    let mut detail = window_caption(&w.bucket, w.end, now, offset);
    if let Some(after) = w.exhausted_after {
        detail.push_str(" · ");
        detail.push_str(&tf("usage.exhausted_in", &[("duration", &format_duration(after.num_seconds()))]));
    } else if w.is_exhausted() {
        detail.push_str(" · ");
        detail.push_str(&t("usage.exhausted"));
    }
    if w.fully_tracked {
        detail.push_str(" · ");
        detail.push_str(&tf(
            "usage.window_tokens",
            &[("tokens", &format_tokens(w.totals.input_total() + w.totals.output))],
        ));
        if let (Some(cost), Some(tokens)) = (w.cost_per_full_quota(), w.tokens_per_full_quota()) {
            detail.push_str(" · ");
            detail.push_str(&tf(
                "usage.full_quota",
                &[("cost", &format_usd(cost)), ("tokens", &format_tokens(tokens))],
            ));
        }
    }
    ui.label(RichText::new(detail).size(SIZE_META).color(TEXT_MUTED));
}

fn draw_footnotes(ui: &mut egui::Ui, report: &UsageReport, now: DateTime<Utc>, offset: FixedOffset) {
    note(
        ui,
        &tf("usage.foot_costs", &[("checked", PRICE_SOURCES_CHECKED)]),
    );
    match report.tracking_since {
        Some(since) => note(
            ui,
            &tf(
                "usage.foot_tracking_since",
                &[("since", &since.with_timezone(&offset).format("%d/%m/%Y %H:%M").to_string())],
            ),
        ),
        None => note(ui, &t("usage.foot_tracking_none")),
    }
    if report.unattributed_calls_month > 0 {
        note(
            ui,
            &tf("usage.foot_unattributed", &[("n", &report.unattributed_calls_month.to_string())]),
        );
    }
    let unpriced: u64 = report.models_month.iter().map(|m| m.totals.unpriced_calls).sum();
    if unpriced > 0 {
        note(ui, &tf("usage.foot_unpriced", &[("n", &unpriced.to_string())]));
    }
    if let Some(alert) = &report.monitor_alert {
        note(ui, &alert.details());
    }
    if report.models_month.iter().any(|m| m.model.ends_with(MONITOR_SUFFIX)) {
        note(
            ui,
            &tf(
                "usage.foot_monitor_rows",
                &[("suffix", MONITOR_SUFFIX.trim()), ("chars", &CHARS_PER_TOKEN.to_string())],
            ),
        );
    }
    if report.unreadable_dbs > 0 {
        note(
            ui,
            &tf("usage.foot_unreadable", &[("n", &report.unreadable_dbs.to_string())]),
        );
    }
    if let Some(at) = report.generated_at {
        note(ui, &format_since((now - at).num_seconds().max(0)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    use crate::antigravity_usage::{AccountTimeline, Generation};
    use crate::quota_history::QuotaSnapshot;
    use crate::usage_report::build_report;

    /// Lays the view out headlessly at the flyout's logical size, once per
    /// language, and returns the widest content it produced.
    fn render(report: Option<&UsageReport>, now: DateTime<Utc>) -> f32 {
        let mut widest = 0.0f32;
        for locale in crate::i18n::LOCALES {
            let width = crate::i18n::with_language(locale.code, || render_in_current_language(report, now));
            widest = widest.max(width);
        }
        widest
    }

    fn render_in_current_language(report: Option<&UsageReport>, now: DateTime<Utc>) -> f32 {
        let ctx = egui::Context::default();
        let mut width = 0.0;
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(430.0, 650.0))),
            ..Default::default()
        };
        let _ = ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    draw_usage(ui, report, 7, now);
                    width = ui.min_rect().width();
                });
            });
        });
        width
    }

    #[test]
    fn renders_loading_empty_and_full_reports() {
        let now = Utc.with_ymd_and_hms(2026, 11, 24, 18, 0, 0).unwrap();
        render(None, now);
        render(Some(&UsageReport::default()), now);

        let path = std::env::temp_dir().join(format!("gemini-quota-view-{}.jsonl", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let mut timeline = AccountTimeline::open(path.clone());
        for m in (0..=600).step_by(5) {
            let at = now - chrono::Duration::minutes(600 - m);
            timeline.observe("someone.with.a.long.local.part@example.com", at).unwrap();
        }
        let gens: Vec<Generation> = (0..50)
            .map(|i| Generation {
                id: format!("bot-{i}"),
                at: now - chrono::Duration::minutes(i * 5),
                model: if i % 3 == 0 { "claude-opus-5-5-medium".into() } else { "gemini-4-neon".into() },
                input_uncached: 120_000,
                cached_input: 2_400_000,
                output: 9_000,
                thinking: 4_000,
            })
            .collect();
        let earlier_reset = now - chrono::Duration::hours(3); // 10:00..15:00, ran out at 12:10
        let snaps = [
            QuotaSnapshot {
                at: now - chrono::Duration::minutes(450),
                account: "someone.with.a.long.local.part@example.com".into(),
                bucket: "gemini-5h".into(),
                remaining_pct: 50.0,
                reset_at: Some(earlier_reset),
            },
            QuotaSnapshot {
                at: now - chrono::Duration::minutes(350),
                account: "someone.with.a.long.local.part@example.com".into(),
                bucket: "gemini-5h".into(),
                remaining_pct: 0.36,
                reset_at: Some(earlier_reset),
            },
            QuotaSnapshot {
                at: now - chrono::Duration::hours(2),
                account: "someone.with.a.long.local.part@example.com".into(),
                bucket: "gemini-5h".into(),
                remaining_pct: 35.0,
                reset_at: Some(now + chrono::Duration::hours(2)),
            },
            QuotaSnapshot {
                at: now - chrono::Duration::hours(2),
                account: "someone.with.a.long.local.part@example.com".into(),
                bucket: "gemini-weekly".into(),
                remaining_pct: 80.0,
                reset_at: Some(now + chrono::Duration::days(6)),
            },
        ];
        let offset = FixedOffset::west_opt(6 * 3600).unwrap();
        let report = build_report(&gens, &timeline, &snaps, now, offset);
        assert_eq!(report.accounts[0].account.as_deref(), Some("someone.with.a.long.local.part@example.com"));
        assert_eq!(report.time_to_exhaust("gemini-5h").map(|s| s.average), Some(chrono::Duration::minutes(130)));
        let width = render(Some(&report), now);
        // 430 pt flyout minus the panel's 8 pt margin on each side.
        assert!(width <= 414.0, "usage view is {width} pt wide, wider than the flyout");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn monitor_calls_are_counted_on_the_active_account_and_the_alert_fits() {
        use crate::monitor_log::{MonitorAlert, MonitorCall};
        let now = Utc.with_ymd_and_hms(2026, 11, 28, 8, 0, 0).unwrap();
        let path = std::env::temp_dir().join(format!("gemini-quota-monitor-view-{}.jsonl", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let mut timeline = AccountTimeline::open(path.clone());
        for m in (0..=60).step_by(5) {
            timeline.observe("ultra@example.com", now - chrono::Duration::minutes(60 - m)).unwrap();
        }
        let call = MonitorCall {
            id: "monitor:1:1".into(),
            at: now - chrono::Duration::minutes(30),
            monitor: "severe_internal_risks_agy".into(),
            model: "gemini-4-hydrogen-sonar".into(),
            trajectory_chars: 300_000,
        };
        let mut report = build_report(&[call.to_generation()], &timeline, &[], now, *Local::now().offset());
        report.monitor_alert =
            Some(MonitorAlert { failed_checks: 754, checks: 836, heavy_calls: 754, heavy_chars: 226_600_000 });

        let model = &report.models_month[0];
        assert_eq!(model.model, "Gemini 4 Hydrogen (monitor)");
        assert_eq!(model.totals.input_uncached, 75_000);
        assert!((model.totals.cost_usd - (75_000.0 * 1.5 + 20.0 * 7.5) / 1e6).abs() < 1e-9);
        assert_eq!(report.accounts[0].account.as_deref(), Some("ultra@example.com"));
        let width = render(Some(&report), now);
        assert!(width <= 414.0, "usage view is {width} pt wide, wider than the flyout");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn long_account_names_are_cut() {
        assert_eq!(short_account("tester01@example.com"), "tester01");
        assert_eq!(short_account("sixteen_chars_ok@x.com"), "sixteen_chars_ok");
        assert_eq!(short_account("someone.with.a.long.local.part@example.com"), "someone.with.a.…");
    }

    #[test]
    fn window_caption_shows_group_span_and_local_reset() {
        let mx = FixedOffset::west_opt(6 * 3600).unwrap();
        let now = Utc.with_ymd_and_hms(2026, 11, 24, 18, 0, 0).unwrap(); // 12:00 local
        let later_today = Utc.with_ymd_and_hms(2026, 11, 24, 21, 0, 0).unwrap();
        let next_week = Utc.with_ymd_and_hms(2026, 11, 30, 16, 30, 0).unwrap();
        let earlier = Utc.with_ymd_and_hms(2026, 11, 24, 15, 5, 0).unwrap();
        crate::i18n::with_language("es", || {
            assert_eq!(window_caption("gemini-5h", later_today, now, mx), "Gemini 5 h · hasta 15:00");
            assert_eq!(window_caption("gemini-weekly", next_week, now, mx), "Gemini 7 d · hasta 30/11 10:30");
            assert_eq!(window_caption("3p-5h", earlier, now, mx), "Claude y GPT 5 h · terminó 09:05");
        });
        crate::i18n::with_language("en", || {
            assert_eq!(window_caption("gemini-5h", later_today, now, mx), "Gemini 5 h · until 15:00");
            assert_eq!(window_caption("3p-5h", earlier, now, mx), "Claude & GPT 5 h · ended 09:05");
        });
    }
}
