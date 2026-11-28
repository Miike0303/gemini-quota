**English** | [Español](README.es.md)

# Gemini Quota Monitor (EarTrumpet style for Windows)

Ultra-light native monitor written in **Rust (`eframe/egui` + `tray-icon`)**, designed to manage and watch in real time the **5-hour quota (`5h`)** and the **weekly quota (`Weekly`)** of **7 or more Google Gemini AI Pro / Ultra accounts** from the Windows system tray.

---

## Main features

- **System tray panel**: it docks to the bottom-right corner, next to the clock, at any Windows scaling. A left click on the icon shows or hides the panel; a right click opens the menu (show/hide, dock, sync, quit).
- **5 h and 7 d quota per account**: one bar per window, with the remaining percentage and the time until the reset. The `Gemini`, `Claude & GPT` and `Both` tabs choose which group of Antigravity models is shown. Bars are neutral and turn amber below 30% and red below 15%.
- **`Use now`**: marks the account that is best to use in the active tab (the most quota available, prioritizing the 5 h window that is about to reset). Its bars are painted green.
- **`In use`**: `Mark as in use` pins the account you are using: it goes first in the list with any sort order and is the highlighted row, even if it is not the recommended one. `Unmark` releases it; with no account in use, the highlighted row is the recommended one.
- **Per-account actions** (on mouse hover): `Mark as in use` or `Unmark`, `Sync`, `Edit` and `Remove`. Remove asks for a second click on `Confirm`. Clicking the name copies the email.
- **Google OAuth sync**: `Add > Link a Google account` opens the browser with an account picker. The quota is read from `loadCodeAssist` + `retrieveUserQuotaSummary` on `daily-cloudcode-pa`, which returns the 5 h and weekly limits of "Gemini Models" and "Claude and GPT models". The `cloudcode-pa` host is not used for the quota: it returns a fixed 100% for any account. Automatic sync runs every 3 minutes (configurable in `Options > Settings`).
- **`Start windows`**: after a Google reset, an account at 100 % with no window only starts counting when it is used. This footer button (visible when there is any such account) sends "hola" with Gemini 4 Hydrogen (Low) from each of those accounts through the official `agy` CLI, so that its 5 h and weekly windows start now and reset together. `agy` and the Antigravity IDE share the Google session stored in the Windows Credential Manager (`gemini:antigravity`): the app swaps it to each account and restores it when it finishes, which is why the button only works with the IDE and `agy` closed. If they are opened during the process, it stops, restores the session and asks you to close and reopen Antigravity. Before changing anything it saves a copy in `%APPDATA%\GeminiQuota\agy_session_backup.json`: if the app is closed midway, or if the IDE was opened during the process, the app restores the original session when it starts, but only if the keychain still holds one of the swapped accounts (a new sign-in is left untouched). Those calls count as CLI usage and the `Usage` tab assigns them to the IDE's active account.
- **Usage (tokens and estimated cost)**: the `Usage` tab reads the tokens of each call directly from Antigravity's local databases (`~/.gemini/antigravity/conversations/*.db` and `~/.gemini/antigravity-cli/conversations/*.db`; they are opened read-only and never modified, although SQLite may create the `-wal` and `-shm` helper files next to them, like any reader): uncached input, cached input, output (includes reasoning) and model. It shows:
  - totals for the last 5 h, today, the last 7 days and the month;
  - the same breakdown per account, with the estimated cost of each one and a "No account" row for what could not be assigned;
  - the breakdown per model;
  - how much Pro quota was consumed in each 5 h and weekly window of each account;
  - how long the 5 h and the weekly quota last on average, from the first use until less than 1 % is left, with the shortest and the longest window (only exhausted windows with the app open since their start count, with the precision of the sync);
  - how much API cost one full quota absorbs;
  - a comparison with AI Ultra 5x and 20x.

  The cost is an estimate (tokens x public API price in `src/pricing.rs`): the subscription is not billed per token. Antigravity does not store which account made each call, so the app records the active account (`agy.onboarding.lastLoginUsername` in `%APPDATA%\Antigravity\app_storage.json`) every 30 s in `%APPDATA%\GeminiQuota\antigravity_accounts.jsonl` (with a heartbeat every 5 min). Calls made while the app was closed are not assigned to any account, and windows with gaps are not used to estimate the cost per full quota.
- **Antigravity safety monitors**: on every agent step, Antigravity calls the model to review the conversation, and those calls are not kept in the conversation databases.
  - **Where they come from**: the app reads them from `%APPDATA%\Antigravity\logs\language_server.log` and stores them in `%APPDATA%\GeminiQuota\monitor_calls.jsonl`, because Antigravity rewrites the log when it restarts.
  - **How they are counted**: they add to the active account's usage as "(monitor)" rows. Their tokens are estimated: characters sent / 4.
  - **Warning**: while the quick filter (`sir_flash_lite`) fails in at least 5 of its runs, and in at least half of them, during the last 10 minutes, the footer shows a warning. In that case every step sends about 300k characters to a larger model and spends extra quota.
- **Manual accounts**: `Add > Manual account` or `Create 7 manual accounts`; the bars can be dragged to set the percentage by hand.
- **Options**: `Always on top`, `Compact view`, `Dock next to the clock` and `Settings`.
- **Languages**: the interface is available in English and Spanish. By default it follows the Windows display language (English when that language is not available); change it in `Options > Settings > Language`. See [Adding a language](#adding-a-language).
- **Design**: graphite ramp tokens from [unslop](https://github.com/heydamir/unslop) in `src/ui_kit.rs` (all text with contrast >= 4.5:1, verified by a test), Segoe UI and Windows 11 rounded corners.

---
- **OAuth client**: the app ships with no embedded OAuth client. It uses, in this order, the one saved in `Options > Settings`, the `GEMINI_QUOTA_OAUTH_CLIENT_ID` and `GEMINI_QUOTA_OAUTH_CLIENT_SECRET` environment variables, or it detects one by itself from the `language_server.exe` of your Antigravity installation, validating it against the IDE's session (you need to have signed in to Antigravity). The detected client is saved in the configuration. If Antigravity is not installed, enter it by hand in Settings or with those variables.

## Build and run

```powershell
# Run in development mode
cargo run

# Build the optimized executable (standalone .exe without a console)
cargo build --release
```

The final executable is produced at:
`GeminiQuota.exe` (and at `target\release\gemini-quota.exe`)

Your accounts' data and tokens are stored locally in:
`%APPDATA%\GeminiQuota\accounts_config.json`

The quota history is stored in `%APPDATA%\GeminiQuota\quota_history.jsonl`: one JSON line (`at`, `account`, `bucket`, `remaining_pct`, `reset_at`) each time the remaining percentage of a bucket (`gemini-5h`, `gemini-weekly`, `3p-5h`, `3p-weekly`) changes after a successful sync. It is used to compute how much quota was consumed in each 5 h and weekly window.

---

## Adding a language

All UI text lives in `locales/<code>.json`, one flat JSON object of `key: text` per language. Placeholders are written `{name}`. To add a language:

1. Copy `locales/en.json` to `locales/<code>.json` (for example `locales/fr.json`) and translate the values. Keep the keys and the `{placeholders}` unchanged.
2. Add one line to `LOCALES` in `src/i18n.rs`:

   ```rust
   Locale { code: "fr", name: "Français", source: include_str!("../locales/fr.json") },
   ```

That is all: the language shows up in `Options > Settings > Language` under its native name, and "follow the system language" picks it when Windows uses it (`fr-FR` maps to `fr`). Missing keys fall back to English. `cargo test` checks that every locale has exactly the same keys and placeholders as `en.json`.

---

## Diagnostics

If a sync fails, the account shows the error and its bars stay at `—` (no data); an invented 100% is never shown.

- **"Google no longer accepts the client this account was linked with"**: the account was linked with the Gemini CLI OAuth client, which Google no longer accepts for individual accounts. Link it again with `Link a Google account`; the existing account is updated by email, not duplicated.

To see Google's raw responses and the sync result of each account:

```powershell
cargo run -- --diagnose
```

To check that the panel appears on screen and responds to the tray icon (at any Windows scaling):

```powershell
cargo build --release
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/tray-smoke.ps1
```

## License

MIT. See [LICENSE](LICENSE).
