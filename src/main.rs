#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod antigravity_usage;
mod app;
mod i18n;
mod jsonl;
mod models;
mod monitor_log;
mod oauth_api;
mod oauth_client;
mod pricing;
mod quota_history;
mod ui_kit;
mod usage_report;
mod usage_view;
mod win_tray;
mod window_starter;

use app::GeminiQuotaApp;
use eframe::egui;
use std::sync::Arc;
use win_tray::{generate_icon_rgba, SystemTrayManager, WINDOW_TITLE};

fn main() -> eframe::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--diagnose") {
        let mut cfg = models::AppConfig::load();
        if let Some((id, secret)) = oauth_client::configured_from_env(&cfg.oauth_client_id, &cfg.oauth_client_secret) {
            (cfg.oauth_client_id, cfg.oauth_client_secret) = (id, secret);
        } else {
            match oauth_client::detect_from_machine() {
                Ok((id, secret)) => (cfg.oauth_client_id, cfg.oauth_client_secret) = (id, secret),
                Err(e) => println!("{e}"),
            }
        }
        println!("Cuentas cargadas: {}", cfg.accounts.len());
        if let Some(acc) = cfg.accounts.iter().find(|a| a.oauth_tokens.is_some()) {
            println!("Probando cuenta: {} ({})", acc.alias, acc.email);
            if let Some(tokens) = &acc.oauth_tokens {
                oauth_api::diagnose_first_oauth_account(
                    tokens,
                    &cfg.oauth_client_id,
                    &cfg.oauth_client_secret,
                );
            }
        } else {
            println!("No hay cuentas con oauth_tokens en accounts_config.json");
        }
        println!("--- RESULTADO DE SYNC POR CUENTA ---");
        for (i, acc) in cfg.accounts.iter().enumerate() {
            let Some(tokens) = &acc.oauth_tokens else {
                println!("#{} manual", i + 1);
                continue;
            };
            match oauth_api::fetch_account_quota(
                tokens,
                &cfg.oauth_client_id,
                &cfg.oauth_client_secret,
            ) {
                Ok(r) => {
                    let pct = |q: &Option<models::QuotaBucket>| {
                        q.as_ref()
                            .map(|b| format!("{:.0}%", b.remaining_pct))
                            .unwrap_or_else(|| "-".into())
                    };
                    println!(
                        "#{} OK 5h={} 7d={} 3p_5h={} 3p_7d={}",
                        i + 1,
                        pct(&r.quota_5h),
                        pct(&r.quota_weekly),
                        pct(&r.quota_3p_5h),
                        pct(&r.quota_3p_weekly)
                    );
                }
                Err(e) => println!("#{} ERROR {}", i + 1, e),
            }
        }
        return Ok(());
    }

    i18n::apply(models::AppConfig::load().language.as_deref());
    let tray = SystemTrayManager::new().ok();

    let win_width = 430.0;
    let win_height = 650.0;

    let icon_rgba = generate_icon_rgba(32);
    let icon_data = Arc::new(egui::IconData {
        rgba: icon_rgba,
        width: 32,
        height: 32,
    });

    let viewport = egui::ViewportBuilder::default()
        .with_title(WINDOW_TITLE)
        .with_inner_size([win_width, win_height])
        .with_min_inner_size([360.0, 380.0])
        .with_decorations(false)
        .with_always_on_top()
        .with_resizable(true)
        .with_icon(icon_data);

    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    eframe::run_native(
        "Gemini Quota Monitor",
        options,
        Box::new(move |cc| Ok(Box::new(GeminiQuotaApp::new(cc, tray)))),
    )
}
