use crate::i18n::{self, t, tf, LOCALES};
use crate::models::{
    display_order, highlighted_account_id, recommended_account_id, Account, AppConfig, AuthMode,
    PoolFilter, QuotaBucket, SortMode,
};
use crate::oauth_client;
use crate::oauth_api::{
    apply_quota_result, fetch_account_quota, import_from_gemini_cli_creds, run_browser_oauth_flow,
    QuotaFetchResult,
};
use crate::win_tray::{
    self, generate_icon_rgba, SystemTrayManager, MENU_DOCK_ID, MENU_QUIT_ID, MENU_SYNC_ID,
    MENU_TOGGLE_ID,
};
use crate::antigravity_usage::{
    antigravity_app_storage_path, read_antigravity_login, AccountTimeline, UsageScanner,
};
use crate::monitor_log::MonitorLogScanner;
use crate::quota_history::{load_snapshots, QuotaHistory};
use crate::usage_report::{build_report, UsageReport};
use crate::usage_view;
use crate::window_starter::{self, StartReport, WindowsSystem, START_MODEL_LABEL};
use chrono::Utc;
use eframe::egui::{
    self, Color32, CornerRadius, CursorIcon, Pos2, Rect, RichText, Sense, Stroke, Vec2,
};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration as StdDuration, Instant};
use tray_icon::{menu::MenuEvent, MouseButton, MouseButtonState, TrayIconEvent};

use crate::ui_kit::*;

pub enum BgMessage {
    OAuthAccountConnected(Result<Account, String>),
    AccountQuotaUpdated {
        account_id: String,
        result: Result<QuotaFetchResult, String>,
    },
    SyncAllRequested,
    UsageReportReady(Box<UsageReport>),
    UsageError(String),
    WindowStartProgress(String),
    WindowsStarted(Result<StartReport, String>),
    /// The Antigravity OAuth client found by background detection.
    ClientDetected(Result<(String, String), String>),
}

/// How long the list of processes that block a window start is reused.
const BLOCKERS_TTL: StdDuration = StdDuration::from_secs(2);

/// Main content of the flyout.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum View {
    Accounts,
    Usage,
}

/// Seconds between polls of the account Antigravity is logged into. A switch
/// is attributed at most this late.
const LOGIN_POLL_SECS: u64 = 30;
/// The usage report is rebuilt every this many login polls.
const REPORT_EVERY_POLLS: u64 = 2;

/// Records which account Antigravity uses and rebuilds the usage report on
/// its own thread, so neither depends on the window being repainted.
/// Detects the OAuth client on a background thread and reports it as `ClientDetected`.
fn spawn_client_detection(tx: &Sender<BgMessage>, ctx: &egui::Context) {
    let (tx, ctx) = (tx.clone(), ctx.clone());
    thread::spawn(move || {
        let _ = tx.send(BgMessage::ClientDetected(oauth_client::detect_from_machine()));
        ctx.request_repaint();
    });
}

fn spawn_usage_worker(ctx: egui::Context, tx: Sender<BgMessage>) {
    thread::spawn(move || {
        let mut timeline = AccountTimeline::open(AccountTimeline::default_path());
        let mut scanner = UsageScanner::new(UsageScanner::default_dirs());
        let mut monitors = MonitorLogScanner::new(
            MonitorLogScanner::default_log_path(),
            MonitorLogScanner::default_store_path(),
        );
        let app_storage = antigravity_app_storage_path();
        let history_path = QuotaHistory::default_path();
        for poll in 0u64.. {
            let now = Utc::now();
            if let Some(account) = read_antigravity_login(&app_storage) {
                if let Err(err) = timeline.observe(&account, now) {
                    let msg = tf("status.save_active_account_failed", &[("err", &err.to_string())]);
                    if tx.send(BgMessage::UsageError(msg)).is_err() {
                        return;
                    }
                }
            }
            if poll % REPORT_EVERY_POLLS == 0 {
                let mut scan = scanner.scan();
                let snapshots = load_snapshots(&history_path);
                let offset = *chrono::Local::now().offset();
                // Safety-monitor calls are model calls the conversation
                // databases do not record; they count against the same quota.
                if let Err(err) = monitors.scan(now, offset) {
                    let msg = tf("status.read_log_failed", &[("err", &err.to_string())]);
                    if tx.send(BgMessage::UsageError(msg)).is_err() {
                        return;
                    }
                }
                scan.generations.extend(monitors.generations());
                scan.generations.sort_by(|a, b| a.at.cmp(&b.at).then_with(|| a.id.cmp(&b.id)));
                let mut report = build_report(&scan.generations, &timeline, &snapshots, now, offset);
                report.unreadable_dbs = scan.unreadable_dbs;
                report.monitor_alert = monitors.alert(now);
                if tx.send(BgMessage::UsageReportReady(Box::new(report))).is_err() {
                    return;
                }
                ctx.request_repaint();
            }
            thread::sleep(StdDuration::from_secs(LOGIN_POLL_SECS));
        }
    });
}

/// Tray events act on the window through Win32 from the tray callback itself: egui does not run
/// `update` while the window is hidden, so polling them there left tray clicks unanswered.
fn install_tray_handlers(ctx: egui::Context, tx: Sender<BgMessage>) {
    let click_ctx = ctx.clone();
    TrayIconEvent::set_event_handler(Some(move |event| {
        if let TrayIconEvent::Click {
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            ..
        } = event
        {
            if let Some(hwnd) = win_tray::find_own_window() {
                win_tray::toggle(hwnd);
            }
            click_ctx.request_repaint();
        }
    }));

    MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
        let hwnd = win_tray::find_own_window();
        match event.id.0.as_str() {
            MENU_TOGGLE_ID => {
                if let Some(h) = hwnd {
                    win_tray::toggle(h);
                }
            }
            MENU_DOCK_ID => {
                if let Some(h) = hwnd {
                    win_tray::show(h);
                    win_tray::dock(h);
                }
            }
            MENU_SYNC_ID => {
                let _ = tx.send(BgMessage::SyncAllRequested);
                if let Some(h) = hwnd {
                    win_tray::show(h);
                }
            }
            // Every config change is saved when it happens, so exiting here loses nothing.
            MENU_QUIT_ID => std::process::exit(0),
            _ => {}
        }
        ctx.request_repaint();
    }));
}

#[derive(Debug, Clone)]
pub struct EditModalState {
    pub account_id: Option<String>,
    pub alias: String,
    pub email: String,
    pub tier: String,
    pub pct_5h: f32,
    pub reset_5h_hours: f32,
    pub pct_weekly: f32,
    pub reset_weekly_days: f32,
    pub pct_3p_5h: f32,
    pub pct_3p_weekly: f32,
}

impl Default for EditModalState {
    fn default() -> Self {
        Self {
            account_id: None,
            alias: String::new(),
            email: String::new(),
            tier: "AI Pro".to_string(),
            pct_5h: 100.0,
            reset_5h_hours: 5.0,
            pct_weekly: 100.0,
            reset_weekly_days: 7.0,
            pct_3p_5h: 100.0,
            pct_3p_weekly: 100.0,
        }
    }
}

pub struct GeminiQuotaApp {
    pub config: AppConfig,
    pub _tray: Option<SystemTrayManager>,
    pub logo_texture: egui::TextureHandle,
    pub tx: Sender<BgMessage>,
    pub rx: Receiver<BgMessage>,
    pub is_oauth_connecting: bool,
    pub status_banner: Option<(String, bool, Instant)>,
    pub edit_modal: Option<EditModalState>,
    pub show_settings_modal: bool,
    pub hovered_row: Option<String>,
    pub delete_confirm: DeleteConfirm,
    pub history: QuotaHistory,
    pub view: View,
    pub usage_report: Option<UsageReport>,
    pub last_auto_sync_check: Instant,
    pub last_auto_reset_tick: Instant,
    pub positioned_initially: bool,
    pub initial_sync_triggered: bool,
    pub window_start_running: bool,
    /// The stale-client self-heal already ran in this app run.
    pub redetected: bool,
    egui_ctx: egui::Context,
    /// Processes that block a window start, and when they were listed.
    pub window_start_blockers: Option<(Instant, Result<Vec<String>, String>)>,
}

impl GeminiQuotaApp {
    pub fn new(cc: &eframe::CreationContext<'_>, tray: Option<SystemTrayManager>) -> Self {
        configure_theme(&cc.egui_ctx);
        let mut config = AppConfig::load();
        i18n::apply(config.language.as_deref());
        let (tx, rx) = mpsc::channel();
        let detecting = match oauth_client::configured_from_env(&config.oauth_client_id, &config.oauth_client_secret) {
            Some((id, secret)) => {
                (config.oauth_client_id, config.oauth_client_secret) = (id, secret);
                false
            }
            None => true,
        };
        if detecting {
            spawn_client_detection(&tx, &cc.egui_ctx);
        }

        let rgba_64 = generate_icon_rgba(64);
        let color_img = egui::ColorImage::from_rgba_unmultiplied([64, 64], &rgba_64);
        let logo_texture = cc.egui_ctx.load_texture(
            "gemini_svg_logo",
            color_img,
            egui::TextureOptions::LINEAR,
        );

        install_tray_handlers(cc.egui_ctx.clone(), tx.clone());
        spawn_usage_worker(cc.egui_ctx.clone(), tx.clone());
        let system = WindowsSystem {
            client_id: config.oauth_client_id.clone(),
            client_secret: config.oauth_client_secret.clone(),
        };
        let recovery = window_starter::recover_interrupted_run(&system, &window_starter::backup_path());

        Self {
            config,
            _tray: tray,
            logo_texture,
            tx,
            rx,
            redetected: false,
            egui_ctx: cc.egui_ctx.clone(),
            is_oauth_connecting: false,
            status_banner: recovery
                .map(|r| match r {
                    Ok(msg) => (msg, false, Instant::now()),
                    Err(msg) => (msg, true, Instant::now()),
                })
                .or_else(|| detecting.then(|| (oauth_client::detecting_msg(), false, Instant::now()))),
            edit_modal: None,
            show_settings_modal: false,
            hovered_row: None,
            delete_confirm: DeleteConfirm::default(),
            history: QuotaHistory::open(QuotaHistory::default_path()),
            view: View::Accounts,
            usage_report: None,
            last_auto_sync_check: Instant::now(),
            last_auto_reset_tick: Instant::now(),
            positioned_initially: false,
            initial_sync_triggered: false,
            window_start_running: false,
            window_start_blockers: None,
        }
    }

    fn window_start_blockers(&mut self) -> Result<Vec<String>, String> {
        let stale = self.window_start_blockers.as_ref().is_none_or(|(at, _)| at.elapsed() >= BLOCKERS_TTL);
        if stale {
            self.window_start_blockers = Some((Instant::now(), window_starter::blocking_now()));
        }
        self.window_start_blockers.as_ref().map_or(Ok(Vec::new()), |(_, b)| b.clone())
    }

    fn trigger_window_start(&mut self) {
        if self.window_start_running {
            return;
        }
        let targets = window_starter::targets(&self.config.accounts, &self.config.oauth_client_id);
        if targets.is_empty() {
            return;
        }
        self.window_start_running = true;
        self.set_status(tf("status.starting_windows", &[("n", &targets.len().to_string())]), false);
        let tx = self.tx.clone();
        let system = WindowsSystem {
            client_id: self.config.oauth_client_id.clone(),
            client_secret: self.config.oauth_client_secret.clone(),
        };
        thread::spawn(move || {
            let progress = tx.clone();
            // The restore guard runs while unwinding; this only keeps the
            // button from staying disabled after a panic.
            let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                window_starter::start_windows(&system, &targets, &window_starter::backup_path(), |msg| {
                    let _ = progress.send(BgMessage::WindowStartProgress(msg));
                })
            }));
            let result = run.unwrap_or_else(|_| Err(t("status.start_windows_unexpected")));
            let _ = tx.send(BgMessage::WindowsStarted(result));
        });
    }

    fn finish_window_start(&mut self, result: Result<StartReport, String>) {
        self.window_start_running = false;
        self.window_start_blockers = None;
        let report = match result {
            Ok(report) => report,
            Err(err) => return self.set_status(err, true),
        };
        let total = report.outcomes.len();
        let mut failures = Vec::new();
        for outcome in report.outcomes {
            match outcome.result {
                Ok(quota) => self.apply_quota_update(&outcome.account_id, Ok(quota)),
                Err(err) => failures.push(format!("{}: {}", outcome.alias, err)),
            }
        }
        let started = total - failures.len();
        let mut summary = tf("status.windows_started", &[("started", &started.to_string()), ("total", &total.to_string())]);
        if !failures.is_empty() {
            summary = format!("{summary}. {}", failures.join(" · "));
        }
        match report.warning {
            Some(warning) => self.set_status(format!("{warning} {summary}"), true),
            None => self.set_status(summary, !failures.is_empty()),
        }
    }

    fn set_status(&mut self, msg: impl Into<String>, is_error: bool) {
        self.status_banner = Some((msg.into(), is_error, Instant::now()));
    }

    fn trigger_oauth_login(&mut self) {
        if self.is_oauth_connecting {
            return;
        }
        if !self.config.has_client() {
            return self.set_status(oauth_client::not_found_msg(), true);
        }
        self.is_oauth_connecting = true;
        self.set_status(t("status.waiting_browser_login"), false);
        let tx = self.tx.clone();
        let client_id = self.config.oauth_client_id.clone();
        let client_secret = self.config.oauth_client_secret.clone();
        let count = self.config.accounts.len();

        thread::spawn(move || {
            let res = run_browser_oauth_flow(&client_id, &client_secret, count);
            let _ = tx.send(BgMessage::OAuthAccountConnected(res));
        });
    }

    fn trigger_import_gemini_cli(&mut self) {
        let tx = self.tx.clone();
        let client_id = self.config.oauth_client_id.clone();
        let client_secret = self.config.oauth_client_secret.clone();
        let count = self.config.accounts.len();

        thread::spawn(move || {
            let res = import_from_gemini_cli_creds(&client_id, &client_secret, count);
            let _ = tx.send(BgMessage::OAuthAccountConnected(res));
        });
    }

    fn sync_single_account(&mut self, account_id: &str) {
        let has_client = self.config.has_client();
        let Some(acc) = self
            .config
            .accounts
            .iter_mut()
            .find(|a| a.id == account_id)
        else {
            return;
        };

        let Some(tokens) = acc.oauth_tokens.clone() else {
            return;
        };

        if acc.is_syncing || !has_client {
            return;
        }
        acc.is_syncing = true;
        let id_clone = acc.id.clone();
        let client_id = self.config.oauth_client_id.clone();
        let client_secret = self.config.oauth_client_secret.clone();
        let tx = self.tx.clone();

        thread::spawn(move || {
            let result = fetch_account_quota(&tokens, &client_id, &client_secret);
            let _ = tx.send(BgMessage::AccountQuotaUpdated {
                account_id: id_clone,
                result,
            });
        });
    }

    fn sync_all_oauth_accounts(&mut self) {
        let ids: Vec<String> = self
            .config
            .accounts
            .iter()
            .filter(|a| a.oauth_tokens.is_some() && !a.is_syncing)
            .map(|a| a.id.clone())
            .collect();

        for id in ids {
            self.sync_single_account(&id);
        }
    }

    fn create_seven_pro_template(&mut self) {
        let existing = self.config.accounts.len();
        for i in 1..=7 {
            let idx = existing + i;
            let acc = Account::new_manual(
                tf("account.default_alias", &[("n", &idx.to_string())]),
                format!("account{}@example.com", idx),
                "AI Pro".to_string(),
                100.0,
                None,
                100.0,
                None,
            );
            self.config.accounts.push(acc);
        }
        if let Some(first) = self.config.accounts.first_mut() {
            first.active_in_use = true;
        }
        self.config.save();
    }

    fn process_background_messages(&mut self) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                BgMessage::ClientDetected(res) => match res {
                    Ok((id, secret)) => {
                        // A full client the user typed while detection ran wins, and the banner stays quiet.
                        if self.config.adopt_client(id, secret) {
                            self.config.save();
                            self.set_status(t("status.client_detected"), false);
                            self.sync_all_oauth_accounts();
                        }
                    }
                    Err(msg) => self.set_status(msg, true),
                },
                BgMessage::OAuthAccountConnected(res) => {
                    self.is_oauth_connecting = false;
                    match res {
                        Ok(new_acc) => {
                            if let Some(existing) = self.config.accounts.iter_mut().find(|a| {
                                !new_acc.email.is_empty()
                                    && a.email.eq_ignore_ascii_case(&new_acc.email)
                            }) {
                                existing.auth_mode = AuthMode::OAuth;
                                existing.oauth_tokens = new_acc.oauth_tokens;
                                existing.quota_5h = new_acc.quota_5h;
                                existing.quota_weekly = new_acc.quota_weekly;
                                existing.quota_3p_5h = new_acc.quota_3p_5h;
                                existing.quota_3p_weekly = new_acc.quota_3p_weekly;
                                existing.quota_argon_weekly = new_acc.quota_argon_weekly;
                                existing.tier = new_acc.tier;
                                existing.last_sync = Some(Utc::now());
                                existing.last_error = new_acc.last_error.clone();
                                let email = existing.email.clone();
                                self.config.save();
                                self.set_status(tf("status.updated", &[("email", &email)]), false);
                            } else {
                                let email = new_acc.email.clone();
                                self.config.accounts.push(new_acc);
                                self.config.save();
                                self.set_status(tf("status.connected", &[("email", &email)]), false);
                            }
                        }
                        Err(err) => {
                            self.set_status(err, true);
                        }
                    }
                }
                BgMessage::AccountQuotaUpdated { account_id, result } => {
                    self.apply_quota_update(&account_id, result);
                }
                BgMessage::WindowStartProgress(msg) => self.set_status(msg, false),
                BgMessage::WindowsStarted(result) => self.finish_window_start(result),
                BgMessage::SyncAllRequested => {
                    self.sync_all_oauth_accounts();
                }
                BgMessage::UsageReportReady(report) => {
                    self.usage_report = Some(*report);
                }
                BgMessage::UsageError(err) => {
                    self.set_status(err, true);
                }
            }
        }
    }

    fn apply_quota_update(&mut self, account_id: &str, result: Result<QuotaFetchResult, String>) {
        let Some(acc) = self.config.accounts.iter_mut().find(|a| a.id == account_id) else {
            return;
        };
        acc.is_syncing = false;
        match result {
            Ok(qres) => {
                apply_quota_result(acc, qres);
                let recorded = self.history.record_account(acc, Utc::now());
                self.config.save();
                if let Err(err) = recorded {
                    self.set_status(tf("status.save_history_failed", &[("err", &err.to_string())]), true);
                }
            }
            Err(err) => {
                let alias = acc.alias.clone();
                acc.last_error = Some(err.clone());
                if oauth_client::should_redetect(self.config.has_client(), &err, self.redetected) {
                    // The saved client is stale: forget it and detect the current one, once per run.
                    self.redetected = true;
                    self.config.clear_client();
                    self.config.save();
                    spawn_client_detection(&self.tx, &self.egui_ctx);
                    self.set_status(oauth_client::detecting_msg(), false);
                } else {
                    self.set_status(format!("{}: {}", alias, err), true);
                }
            }
        }
    }

    fn dock_window(&self) {
        if let Some(hwnd) = win_tray::find_own_window() {
            win_tray::dock(hwnd);
        }
    }

    fn hide_window(&self) {
        if let Some(hwnd) = win_tray::find_own_window() {
            win_tray::hide(hwnd);
        }
    }
}

impl eframe::App for GeminiQuotaApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        egui::Rgba::from(BG_PAGE).to_array()
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        ctx.request_repaint_after(StdDuration::from_millis(250));

        if !self.positioned_initially {
            self.positioned_initially = true;
            if let Some(hwnd) = win_tray::find_own_window() {
                win_tray::round_corners(hwnd);
                win_tray::dock(hwnd);
            }
            let level = if self.config.always_on_top {
                egui::WindowLevel::AlwaysOnTop
            } else {
                egui::WindowLevel::Normal
            };
            ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(level));
        }

        if !self.initial_sync_triggered {
            self.initial_sync_triggered = true;
            if self.config.accounts.iter().any(|a| a.oauth_tokens.is_some()) {
                self.sync_all_oauth_accounts();
            }
        }

        self.process_background_messages();

        if self.last_auto_reset_tick.elapsed() >= StdDuration::from_secs(1) {
            self.last_auto_reset_tick = Instant::now();
            let mut any_reset = false;
            for acc in &mut self.config.accounts {
                if acc.check_auto_resets() {
                    any_reset = true;
                }
            }
            if any_reset {
                self.config.save();
            }
        }

        let sync_interval =
            StdDuration::from_secs((self.config.auto_sync_minutes.max(1) as u64) * 60);
        if self.last_auto_sync_check.elapsed() >= sync_interval {
            self.last_auto_sync_check = Instant::now();
            if self.config.accounts.iter().any(|a| a.oauth_tokens.is_some()) {
                self.sync_all_oauth_accounts();
            }
        }

        if let Some((_, _, ts)) = &self.status_banner {
            if ts.elapsed() > StdDuration::from_secs(6) {
                self.status_banner = None;
            }
        }

        egui::TopBottomPanel::top("header")
            .frame(egui::Frame::NONE.fill(BG_PAGE).inner_margin(egui::Margin {
                left: 16,
                right: 12,
                top: 12,
                bottom: 12,
            }))
            .show(ctx, |ui| {
                self.draw_header(ctx, ui);
                ui.add_space(SPACE_3);
                self.draw_toolbar(ui);
            });

        egui::TopBottomPanel::bottom("footer")
            .frame(
                egui::Frame::NONE
                    .fill(BG_PAGE)
                    .inner_margin(egui::Margin::symmetric(16, 8)),
            )
            .show(ctx, |ui| self.draw_footer(ui));

        egui::CentralPanel::default()
            .frame(
                egui::Frame::NONE
                    .fill(BG_PAGE)
                    .inner_margin(egui::Margin::symmetric(8, 8)),
            )
            .show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if self.view == View::Usage {
                            let pro_accounts =
                                self.config.accounts.iter().filter(|a| a.oauth_tokens.is_some()).count();
                            usage_view::draw_usage(ui, self.usage_report.as_ref(), pro_accounts, Utc::now());
                        } else if self.config.accounts.is_empty() {
                            self.draw_empty_state(ui);
                        } else {
                            self.draw_accounts_list(ctx, ui);
                        }
                    });
            });

        self.draw_modals(ctx);
    }
}

/// Which quota bucket a row shows.
#[derive(Clone, Copy)]
enum BucketSel {
    Gemini5h,
    GeminiWeekly,
    Other5h,
    OtherWeekly,
}

fn quota_rows(pool: PoolFilter) -> &'static [(&'static str, BucketSel)] {
    match pool {
        PoolFilter::GeminiOnly => &[("5 h", BucketSel::Gemini5h), ("7 d", BucketSel::GeminiWeekly)],
        PoolFilter::ClaudeGptOnly => &[("5 h", BucketSel::Other5h), ("7 d", BucketSel::OtherWeekly)],
        PoolFilter::Both => &[
            ("Gemini 5 h", BucketSel::Gemini5h),
            ("Gemini 7 d", BucketSel::GeminiWeekly),
            ("Claude 5 h", BucketSel::Other5h),
            ("Claude 7 d", BucketSel::OtherWeekly),
        ],
    }
}

/// Draws one quota row for `sel`; returns true when the user dragged the bar to a new value.
fn draw_bucket_row(
    ui: &mut egui::Ui,
    acc: &mut Account,
    sel: BucketSel,
    label: &str,
    label_w: f32,
    stale: bool,
    emphasized: bool,
) -> bool {
    match sel {
        BucketSel::Gemini5h => draw_quota_row(ui, label, label_w, &mut acc.quota_5h, stale, emphasized),
        BucketSel::GeminiWeekly => {
            draw_quota_row(ui, label, label_w, &mut acc.quota_weekly, stale, emphasized)
        }
        BucketSel::Other5h | BucketSel::OtherWeekly => {
            let is_5h = matches!(sel, BucketSel::Other5h);
            let slot = if is_5h {
                &mut acc.quota_3p_5h
            } else {
                &mut acc.quota_3p_weekly
            };
            let mut bucket = slot.clone().unwrap_or_else(|| {
                if is_5h {
                    QuotaBucket::new_5h(100.0, None)
                } else {
                    QuotaBucket::new_weekly(100.0, None)
                }
            });
            let changed = draw_quota_row(ui, label, label_w, &mut bucket, stale, emphasized);
            if changed {
                *slot = Some(bucket);
            }
            changed
        }
    }
}

impl GeminiQuotaApp {
    fn draw_header(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        let header = ui.available_rect_before_wrap();
        let drag = ui.interact(
            Rect::from_min_size(header.min, Vec2::new(header.width(), 24.0)),
            ui.id().with("header_drag"),
            Sense::drag(),
        );
        if drag.drag_started() {
            ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
        }

        ui.horizontal(|ui| {
            ui.add(egui::Image::new((self.logo_texture.id(), Vec2::splat(16.0))));
            ui.label(RichText::new("Gemini Quota").size(SIZE_TITLE).color(TEXT_PRIMARY));
            ui.label(
                RichText::new(account_count_label(self.config.accounts.len()))
                    .size(SIZE_META)
                    .color(TEXT_MUTED),
            );

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = SPACE_1;
                if chrome_button(ui, "×").on_hover_text(t("header.quit")).clicked() {
                    self.config.save();
                    std::process::exit(0);
                }
                if chrome_button(ui, "—").on_hover_text(t("header.hide")).clicked() {
                    self.hide_window();
                }
                ui.add_space(SPACE_2);
                ui.menu_button(menu_title(&t("menu.options")), |ui| self.draw_options_menu(ctx, ui));
                ui.menu_button(menu_title(&t("menu.add")), |ui| self.draw_add_menu(ui));
            });
        });
    }

    fn draw_options_menu(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        if ui.checkbox(&mut self.config.always_on_top, t("options.always_on_top")).changed() {
            self.config.save();
            let level = if self.config.always_on_top {
                egui::WindowLevel::AlwaysOnTop
            } else {
                egui::WindowLevel::Normal
            };
            ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(level));
        }
        if ui.checkbox(&mut self.config.compact_mode, t("options.compact")).changed() {
            self.config.save();
        }
        if ui.button(t("options.dock")).clicked() {
            self.dock_window();
            ui.close_menu();
        }
        ui.separator();
        if ui.button(t("options.settings")).clicked() {
            self.show_settings_modal = true;
            ui.close_menu();
        }
    }

    fn draw_add_menu(&mut self, ui: &mut egui::Ui) {
        if ui.button(t("add.link_google")).clicked() {
            ui.close_menu();
            self.trigger_oauth_login();
        }
        if ui.button(t("add.import_cli")).clicked() {
            ui.close_menu();
            self.trigger_import_gemini_cli();
        }
        if ui.button(t("add.manual")).clicked() {
            ui.close_menu();
            let next_num = self.config.accounts.len() + 1;
            self.edit_modal = Some(EditModalState {
                alias: tf("account.default_alias", &[("n", &next_num.to_string())]),
                email: format!("account{}@example.com", next_num),
                ..EditModalState::default()
            });
        }
    }

    fn draw_toolbar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = SPACE_1;
            let pools = [
                (PoolFilter::GeminiOnly, t("pool.gemini")),
                (PoolFilter::ClaudeGptOnly, t("pool.claude_gpt")),
                (PoolFilter::Both, t("pool.both")),
            ];
            for (pool, label) in pools {
                let selected = self.view == View::Accounts && self.config.pool_filter == pool;
                if ui.add(tab_button(&label, selected)).clicked() && !selected {
                    self.view = View::Accounts;
                    if self.config.pool_filter != pool {
                        self.config.pool_filter = pool;
                        self.config.save();
                    }
                }
            }
            ui.separator();
            let usage_selected = self.view == View::Usage;
            if ui.add(tab_button(&t("tab.usage"), usage_selected)).clicked() {
                self.view = View::Usage;
            }

            if self.view == View::Usage {
                return;
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let title = tf("toolbar.sort", &[("mode", &self.config.sort_mode.label())]);
                ui.menu_button(menu_title(&title), |ui| {
                    for mode in SortMode::ALL {
                        if ui
                            .selectable_label(self.config.sort_mode == mode, mode.label())
                            .clicked()
                        {
                            self.config.sort_mode = mode;
                            self.config.save();
                            ui.close_menu();
                        }
                    }
                });
            });
        });
    }

    fn draw_footer(&mut self, ui: &mut egui::Ui) {
        let syncing = self.is_oauth_connecting || self.config.accounts.iter().any(|a| a.is_syncing);
        ui.horizontal(|ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let label = if syncing { t("footer.syncing") } else { t("footer.sync") };
                let button =
                    egui::Button::new(RichText::new(label).size(SIZE_META).color(TEXT_SECONDARY))
                        .frame(false);
                if ui.add_enabled(!syncing, button).clicked() {
                    self.sync_all_oauth_accounts();
                }
                self.draw_window_start_button(ui);

                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    if let Some((msg, is_err, _)) = &self.status_banner {
                        let color = if *is_err { DANGER } else { TEXT_SECONDARY };
                        ui.add(
                            egui::Label::new(RichText::new(msg).size(SIZE_META).color(color))
                                .truncate(),
                        )
                        .on_hover_text(msg.as_str());
                    } else if let Some(alert) =
                        self.usage_report.as_ref().and_then(|r| r.monitor_alert.as_ref())
                    {
                        let summary = alert.summary();
                        ui.add(
                            egui::Label::new(RichText::new(&summary).size(SIZE_META).color(WARNING))
                                .truncate(),
                        )
                        .on_hover_text(alert.details());
                    } else if let Some(last) = self
                        .config
                        .accounts
                        .iter()
                        .filter(|a| a.oauth_tokens.is_some())
                        .filter_map(|a| a.last_sync)
                        .max()
                    {
                        let secs = (Utc::now() - last).num_seconds().max(0);
                        ui.label(RichText::new(format_since(secs)).size(SIZE_META).color(TEXT_MUTED));
                    }
                });
            });
        });
    }

    /// "Iniciar ventanas": shown while some account is full with no window, and
    /// enabled only while the IDE and `agy` are closed.
    fn draw_window_start_button(&mut self, ui: &mut egui::Ui) {
        let pending = window_starter::accounts_to_start(&self.config.accounts, &self.config.oauth_client_id).len();
        if pending == 0 && !self.window_start_running {
            return;
        }
        let label = if self.window_start_running {
            t("windows.starting")
        } else {
            tf("windows.start", &[("n", &pending.to_string())])
        };
        let blockers = self.window_start_blockers();
        let hover = match &blockers {
            Ok(names) if !names.is_empty() => tf("windows.close_to_use", &[("names", &names.join(", "))]),
            Ok(_) => tf("windows.hover", &[("model", START_MODEL_LABEL)]),
            Err(err) => err.clone(),
        };
        let enabled = !self.window_start_running && blockers.is_ok_and(|names| names.is_empty());
        let button = egui::Button::new(RichText::new(label).size(SIZE_META).color(TEXT_SECONDARY)).frame(false);
        let response = ui.add_enabled(enabled, button).on_hover_text(&hover).on_disabled_hover_text(&hover);
        if response.clicked() {
            self.trigger_window_start();
        }
    }

    fn draw_empty_state(&mut self, ui: &mut egui::Ui) {
        ui.add_space(48.0);
        ui.vertical_centered(|ui| {
            ui.add(egui::Image::new((self.logo_texture.id(), Vec2::splat(32.0))));
            ui.add_space(SPACE_3);
            ui.label(RichText::new(t("empty.title")).size(SIZE_TITLE).color(TEXT_PRIMARY));
            ui.add_space(SPACE_1);
            ui.label(
                RichText::new(t("empty.hint"))
                    .size(SIZE_BODY)
                    .color(TEXT_SECONDARY),
            );
            ui.add_space(SPACE_3 * 2.0);
            if ui
                .add_sized([240.0, 32.0], primary_button(&t("add.link_google")))
                .clicked()
            {
                self.trigger_oauth_login();
            }
            ui.add_space(SPACE_2);
            if ui
                .add_sized([240.0, 32.0], secondary_button(&t("empty.seven_manual")))
                .clicked()
            {
                self.create_seven_pro_template();
            }
        });
    }

    fn draw_accounts_list(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        let pool = self.config.pool_filter;
        let accounts = &self.config.accounts;
        let indices = display_order(accounts, self.config.sort_mode, pool);
        let recommended = recommended_account_id(accounts, pool);
        let highlighted = highlighted_account_id(accounts, recommended.as_deref());

        let mut action_sync_id: Option<String> = None;
        let mut action_delete_id: Option<String> = None;
        // Some(Some(id)) marks `id` in use, Some(None) clears the mark.
        let mut action_set_active_id: Option<Option<String>> = None;
        let mut action_open_edit: Option<EditModalState> = None;
        let mut action_copy_email: Option<String> = None;
        let mut hovered_now: Option<String> = None;
        let mut config_dirty = false;

        let now = Instant::now();
        let compact = self.config.compact_mode;
        let rows = quota_rows(pool);
        let label_w = if pool == PoolFilter::Both { 76.0 } else { 32.0 };
        let count = indices.len();

        for (pos, idx) in indices.into_iter().enumerate() {
            let acc = &mut self.config.accounts[idx];
            let is_recommended = recommended.as_deref() == Some(acc.id.as_str());
            let hovered = self.hovered_row.as_deref() == Some(acc.id.as_str());
            let delete_pending = self.delete_confirm.is_pending(&acc.id, now);
            let stale = acc.quota_is_stale();

            let fill = if highlighted.as_deref() == Some(acc.id.as_str()) {
                BG_RAISED
            } else if hovered {
                BG_CARD
            } else {
                Color32::TRANSPARENT
            };
            let row = egui::Frame::NONE
                .fill(fill)
                .corner_radius(CornerRadius::same(RADIUS_ROW))
                .inner_margin(egui::Margin::symmetric(8, if compact { 4 } else { 6 }))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        let (title, subtitle) = account_title(acc);
                        let title_resp = ui
                            .add(
                                egui::Label::new(
                                    RichText::new(title).size(SIZE_BODY).color(TEXT_PRIMARY),
                                )
                                .sense(Sense::click()),
                            )
                            .on_hover_text(tf("row.copy_email_hint", &[("email", &acc.email)]));
                        if title_resp.hovered() {
                            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                        }
                        if title_resp.clicked() && !acc.email.is_empty() {
                            ctx.copy_text(acc.email.clone());
                            action_copy_email = Some(acc.email.clone());
                        }
                        if let Some(alias) = subtitle {
                            ui.label(RichText::new(alias).size(SIZE_META).color(TEXT_MUTED));
                        }

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = SPACE_3;
                            if hovered || delete_pending {
                                let (label, color) = if delete_pending {
                                    (t("row.confirm"), DANGER)
                                } else {
                                    (t("row.remove"), TEXT_SECONDARY)
                                };
                                let mut remove = row_action(ui, &label, color);
                                if delete_pending {
                                    remove = remove.on_hover_text(t("row.remove_hint"));
                                }
                                if remove.clicked() && self.delete_confirm.click(&acc.id, now) {
                                    action_delete_id = Some(acc.id.clone());
                                }
                                if row_action(ui, &t("row.edit"), TEXT_SECONDARY).clicked() {
                                    action_open_edit = Some(edit_state_for(acc));
                                }
                                if acc.oauth_tokens.is_some() {
                                    let label = if acc.is_syncing {
                                        t("footer.syncing")
                                    } else {
                                        t("footer.sync")
                                    };
                                    if row_action(ui, &label, TEXT_SECONDARY).clicked() {
                                        action_sync_id = Some(acc.id.clone());
                                    }
                                }
                                if acc.active_in_use {
                                    if row_action(ui, &t("row.unmark"), TEXT_SECONDARY)
                                        .on_hover_text(t("row.unmark_hint"))
                                        .clicked()
                                    {
                                        action_set_active_id = Some(None);
                                    }
                                } else if row_action(ui, &t("row.mark"), TEXT_SECONDARY)
                                    .on_hover_text(t("row.mark_hint"))
                                    .clicked()
                                {
                                    action_set_active_id = Some(Some(acc.id.clone()));
                                }
                            } else if acc.active_in_use {
                                ui.label(RichText::new(t("row.in_use")).size(SIZE_META).color(TEXT_PRIMARY));
                            } else if is_recommended {
                                ui.label(RichText::new(t("row.use_now")).size(SIZE_META).color(ACCENT));
                            }
                        });
                    });

                    if compact {
                        ui.spacing_mut().item_spacing.y = 0.0;
                    }
                    for &(label, sel) in rows {
                        if draw_bucket_row(ui, acc, sel, label, label_w, stale, is_recommended) {
                            config_dirty = true;
                        }
                    }

                    if let Some(err) = &acc.last_error {
                        ui.add(
                            egui::Label::new(RichText::new(err).size(SIZE_META).color(DANGER))
                                .truncate(),
                        )
                        .on_hover_text(err.as_str());
                    }
                });

            if row.response.contains_pointer() {
                hovered_now = Some(self.config.accounts[idx].id.clone());
            }
            if pos + 1 < count {
                ui.add_space(SPACE_1);
            }
        }
        self.hovered_row = hovered_now;

        if let Some(email) = action_copy_email {
            self.set_status(tf("status.email_copied", &[("email", &email)]), false);
        }
        if let Some(active_id) = action_set_active_id {
            for acc in &mut self.config.accounts {
                acc.active_in_use = active_id.as_deref() == Some(acc.id.as_str());
            }
            config_dirty = true;
        }
        if let Some(del_id) = action_delete_id {
            self.config.accounts.retain(|a| a.id != del_id);
            config_dirty = true;
        }
        if let Some(edit_state) = action_open_edit {
            self.edit_modal = Some(edit_state);
        }
        if config_dirty {
            self.config.save();
        }
        if let Some(sync_id) = action_sync_id {
            self.sync_single_account(&sync_id);
        }
    }

    fn draw_modals(&mut self, ctx: &egui::Context) {
        if let Some(mut modal) = self.edit_modal.clone() {
            let mut close_modal = false;
            let mut save_modal = false;

            egui::Window::new(if modal.account_id.is_some() {
                t("edit.title_edit")
            } else {
                t("edit.title_new")
            })
            .id(egui::Id::new("edit_account_window"))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .fixed_size([340.0, 320.0])
            .show(ctx, |ui| {
                egui::Grid::new("edit_acc_grid")
                    .num_columns(2)
                    .spacing([SPACE_3, SPACE_2])
                    .show(ui, |ui| {
                        form_label(ui, &t("edit.email"));
                        ui.text_edit_singleline(&mut modal.email);
                        ui.end_row();

                        form_label(ui, &t("edit.alias"));
                        ui.text_edit_singleline(&mut modal.alias);
                        ui.end_row();

                        form_label(ui, &t("edit.gemini_5h"));
                        ui.add(percent_slider(&mut modal.pct_5h));
                        ui.end_row();

                        form_label(ui, &t("edit.reset_5h"));
                        ui.add(
                            egui::Slider::new(&mut modal.reset_5h_hours, 0.0..=5.0)
                                .suffix(" h")
                                .fixed_decimals(1),
                        );
                        ui.end_row();

                        form_label(ui, &t("edit.gemini_7d"));
                        ui.add(percent_slider(&mut modal.pct_weekly));
                        ui.end_row();

                        form_label(ui, &t("edit.reset_7d"));
                        ui.add(
                            egui::Slider::new(&mut modal.reset_weekly_days, 0.0..=7.0)
                                .suffix(" d")
                                .fixed_decimals(1),
                        );
                        ui.end_row();

                        form_label(ui, &t("edit.claude_gpt_5h"));
                        ui.add(percent_slider(&mut modal.pct_3p_5h));
                        ui.end_row();

                        form_label(ui, &t("edit.claude_gpt_7d"));
                        ui.add(percent_slider(&mut modal.pct_3p_weekly));
                        ui.end_row();
                    });

                ui.add_space(SPACE_3);
                ui.horizontal(|ui| {
                    if ui.add(primary_button(&t("common.save"))).clicked() {
                        save_modal = true;
                    }
                    if ui.add(secondary_button(&t("common.cancel"))).clicked() {
                        close_modal = true;
                    }
                });
            });

            if save_modal {
                let mins_5h = if modal.pct_5h >= 99.9 || modal.reset_5h_hours <= 0.01 {
                    None
                } else {
                    Some((modal.reset_5h_hours * 60.0) as i64)
                };
                let mins_wk = if modal.pct_weekly >= 99.9 || modal.reset_weekly_days <= 0.01 {
                    None
                } else {
                    Some((modal.reset_weekly_days * 24.0 * 60.0) as i64)
                };

                if let Some(id) = &modal.account_id {
                    if let Some(acc) = self.config.accounts.iter_mut().find(|a| &a.id == id) {
                        acc.alias = modal.alias.clone();
                        acc.email = modal.email.clone();
                        acc.tier = modal.tier.clone();
                        acc.quota_5h = QuotaBucket::new_5h(modal.pct_5h, mins_5h);
                        acc.quota_weekly = QuotaBucket::new_weekly(modal.pct_weekly, mins_wk);
                        acc.quota_3p_5h = Some(QuotaBucket::new_5h(modal.pct_3p_5h, None));
                        acc.quota_3p_weekly =
                            Some(QuotaBucket::new_weekly(modal.pct_3p_weekly, None));
                    }
                } else {
                    let alias = if modal.alias.trim().is_empty() {
                        tf("account.default_alias", &[("n", &(self.config.accounts.len() + 1).to_string())])
                    } else {
                        modal.alias.clone()
                    };
                    let mut new_acc = Account::new_manual(
                        alias,
                        modal.email.clone(),
                        modal.tier.clone(),
                        modal.pct_5h,
                        mins_5h,
                        modal.pct_weekly,
                        mins_wk,
                    );
                    new_acc.quota_3p_5h = Some(QuotaBucket::new_5h(modal.pct_3p_5h, None));
                    new_acc.quota_3p_weekly =
                        Some(QuotaBucket::new_weekly(modal.pct_3p_weekly, None));
                    self.config.accounts.push(new_acc);
                }
                self.config.save();
                self.edit_modal = None;
            } else if close_modal {
                self.edit_modal = None;
            } else {
                self.edit_modal = Some(modal);
            }
        }

        if self.show_settings_modal {
            let mut close_settings = false;
            let mut language_changed = false;
            egui::Window::new(t("options.settings"))
                .id(egui::Id::new("settings_window"))
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .fixed_size([340.0, 270.0])
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        form_label(ui, &t("settings.sync_every"));
                        ui.add(
                            egui::Slider::new(&mut self.config.auto_sync_minutes, 1..=30)
                                .suffix(" min"),
                        );
                    });

                    ui.add_space(SPACE_2);
                    ui.horizontal(|ui| {
                        form_label(ui, &t("settings.language"));
                        language_changed = language_selector(ui, &mut self.config.language);
                    });

                    ui.add_space(SPACE_2);
                    form_label(ui, &t("settings.client_id"));
                    ui.text_edit_singleline(&mut self.config.oauth_client_id);

                    ui.add_space(SPACE_1);
                    form_label(ui, &t("settings.client_secret"));
                    ui.add(
                        egui::TextEdit::singleline(&mut self.config.oauth_client_secret)
                            .password(true),
                    );

                    ui.add_space(SPACE_3);
                    ui.horizontal(|ui| {
                        if ui.add(primary_button(&t("common.save"))).clicked() {
                            self.config.save();
                            close_settings = true;
                        }
                        if ui.add(secondary_button(&t("empty.seven_manual"))).clicked() {
                            self.create_seven_pro_template();
                            close_settings = true;
                        }
                    });
                });

            if language_changed {
                i18n::apply(self.config.language.as_deref());
                if let Some(tray) = &self._tray {
                    tray.refresh_texts();
                }
                self.config.save();
            }
            if close_settings {
                self.show_settings_modal = false;
            }
        }
    }
}

fn edit_state_for(acc: &Account) -> EditModalState {
    EditModalState {
        account_id: Some(acc.id.clone()),
        alias: acc.alias.clone(),
        email: acc.email.clone(),
        tier: acc.tier.clone(),
        pct_5h: acc.quota_5h.remaining_pct,
        reset_5h_hours: acc
            .quota_5h
            .seconds_until_reset()
            .map(|s| s as f32 / 3600.0)
            .unwrap_or(5.0),
        pct_weekly: acc.quota_weekly.remaining_pct,
        reset_weekly_days: acc
            .quota_weekly
            .seconds_until_reset()
            .map(|s| s as f32 / 86400.0)
            .unwrap_or(7.0),
        pct_3p_5h: acc.quota_3p_5h.as_ref().map(|q| q.remaining_pct).unwrap_or(100.0),
        pct_3p_weekly: acc
            .quota_3p_weekly
            .as_ref()
            .map(|q| q.remaining_pct)
            .unwrap_or(100.0),
    }
}

/// One quota row: [label column] [bar] [countdown] [percentage].
/// The bar is draggable to set a manual value; `stale` shows no data after a failed sync.
fn draw_quota_row(
    ui: &mut egui::Ui,
    label: &str,
    label_w: f32,
    bucket: &mut QuotaBucket,
    stale: bool,
    emphasized: bool,
) -> bool {
    const ROW_H: f32 = 16.0;
    const PCT_W: f32 = 40.0;
    const COUNTDOWN_W: f32 = 56.0;

    let mut changed = false;
    let total_w = ui.available_width();
    let (row_rect, _) = ui.allocate_exact_size(Vec2::new(total_w, ROW_H), Sense::hover());
    let bar_w = (total_w - label_w - COUNTDOWN_W - PCT_W - SPACE_2).max(40.0);
    let mid_y = row_rect.center().y;

    let bar_hit = Rect::from_min_size(
        Pos2::new(row_rect.left() + label_w, row_rect.top()),
        Vec2::new(bar_w, ROW_H),
    );
    let bar_resp = ui.interact(
        bar_hit,
        ui.id().with(label).with(bar_hit.min.y as i32),
        Sense::click_and_drag(),
    );
    if !stale {
        if bar_resp.hovered() {
            ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
        }
        if bar_resp.dragged() || bar_resp.clicked() {
            if let Some(pos) = bar_resp.interact_pointer_pos() {
                let rel = ((pos.x - bar_hit.left()) / bar_hit.width()).clamp(0.0, 1.0);
                let new_pct = (rel * 100.0).round();
                if (new_pct - bucket.remaining_pct).abs() >= 0.5 {
                    bucket.remaining_pct = new_pct;
                    bucket.ensure_default_timer_if_needed();
                    changed = true;
                }
            }
        }
    }

    let painter = ui.painter();
    painter.text(
        Pos2::new(row_rect.left(), mid_y),
        egui::Align2::LEFT_CENTER,
        label,
        egui::FontId::proportional(SIZE_META),
        TEXT_SECONDARY,
    );

    let track = Rect::from_center_size(bar_hit.center(), Vec2::new(bar_w, 4.0));
    painter.rect_filled(track, CornerRadius::same(2), BG_TRACK);
    if !stale {
        let frac = (bucket.remaining_pct / 100.0).clamp(0.0, 1.0);
        if frac > 0.005 {
            let fill = Rect::from_min_size(track.min, Vec2::new((bar_w * frac).max(4.0), 4.0));
            painter.rect_filled(
                fill,
                CornerRadius::same(2),
                bar_fill(bucket.remaining_pct, emphasized),
            );
        }
        let countdown = bucket.countdown_label();
        if countdown != "—" {
            painter.text(
                Pos2::new(row_rect.right() - PCT_W - SPACE_2, mid_y),
                egui::Align2::RIGHT_CENTER,
                countdown,
                egui::FontId::proportional(SIZE_META),
                TEXT_MUTED,
            );
        }
    }

    painter.text(
        Pos2::new(row_rect.right(), mid_y),
        egui::Align2::RIGHT_CENTER,
        if stale {
            "—".to_string()
        } else {
            format!("{:.0}%", bucket.remaining_pct)
        },
        egui::FontId::proportional(SIZE_BODY),
        if stale { TEXT_MUTED } else { TEXT_PRIMARY },
    );

    changed
}

/// Language dropdown: the system language plus every registered locale by its native name.
/// Returns true when the choice changed.
fn language_selector(ui: &mut egui::Ui, language: &mut Option<String>) -> bool {
    let selected = match language.as_deref().and_then(|code| LOCALES.iter().find(|l| l.code == code)) {
        Some(locale) => locale.name.to_string(),
        None => t("settings.language_system"),
    };
    let mut changed = false;
    egui::ComboBox::from_id_salt("language_selector")
        .selected_text(selected)
        .show_ui(ui, |ui| {
            if ui.selectable_label(language.is_none(), t("settings.language_system")).clicked() && language.is_some() {
                *language = None;
                changed = true;
            }
            for locale in LOCALES {
                let is_current = language.as_deref() == Some(locale.code);
                if ui.selectable_label(is_current, locale.name).clicked() && !is_current {
                    *language = Some(locale.code.to_string());
                    changed = true;
                }
            }
        });
    changed
}

fn tab_button(label: &str, selected: bool) -> egui::Button<'static> {
    egui::Button::new(
        RichText::new(label.to_owned())
            .size(SIZE_BODY)
            .color(if selected { TEXT_PRIMARY } else { TEXT_SECONDARY }),
    )
    .fill(if selected { BG_RAISED } else { Color32::TRANSPARENT })
    .stroke(if selected { Stroke::new(1.0, HAIRLINE) } else { Stroke::NONE })
    .corner_radius(CornerRadius::same(RADIUS_CONTROL))
}

fn menu_title(text: &str) -> RichText {
    RichText::new(text).size(SIZE_BODY).color(TEXT_SECONDARY)
}

fn chrome_button(ui: &mut egui::Ui, glyph: &str) -> egui::Response {
    ui.add(
        egui::Button::new(RichText::new(glyph).size(SIZE_BODY).color(TEXT_SECONDARY))
            .frame(false)
            .min_size(Vec2::new(24.0, 24.0)),
    )
}

fn row_action(ui: &mut egui::Ui, label: &str, color: Color32) -> egui::Response {
    let resp = ui.add(
        egui::Label::new(RichText::new(label).size(SIZE_META).color(color)).sense(Sense::click()),
    );
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    resp
}

fn primary_button(text: &str) -> egui::Button<'static> {
    egui::Button::new(RichText::new(text.to_owned()).size(SIZE_BODY).color(BG_PAGE))
        .fill(TEXT_PRIMARY)
        .corner_radius(CornerRadius::same(RADIUS_CONTROL))
}

fn secondary_button(text: &str) -> egui::Button<'static> {
    egui::Button::new(RichText::new(text.to_owned()).size(SIZE_BODY).color(TEXT_PRIMARY))
        .fill(BG_RAISED)
        .stroke(Stroke::new(1.0, HAIRLINE))
        .corner_radius(CornerRadius::same(RADIUS_CONTROL))
}

fn form_label(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text).size(SIZE_BODY).color(TEXT_SECONDARY));
}

fn percent_slider(value: &mut f32) -> egui::Slider<'_> {
    egui::Slider::new(value, 0.0..=100.0).suffix("%").fixed_decimals(0)
}
