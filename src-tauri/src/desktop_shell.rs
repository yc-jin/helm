use crate::app_bus::{
    emit_quota_delta, emit_quota_events, read_quota_accounts, require_main_window,
    schedule_open_command,
};
use quota_engine::{
    account_service::message,
    quota_watch::{self, Settings},
    windows_startup::StartupRegistration,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    io,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    },
    time::Duration,
};
use tauri::{AppHandle, Manager, State, WebviewWindow};
use tauri_plugin_notification::NotificationExt;
use tokio::sync::Notify;
use usage_engine::{
    store_io::atomic,
    time::{iso_from_ms, local_minutes_of_day, now_ms},
};

pub const TRAY: &str = "quotadock";
pub const CURRENT_ONBOARDING_VERSION: u32 = 2;
const KEEP: usize = 40;
const NOTICE_COOLDOWN_MS: i64 = 15 * 60 * 1000;

fn default_true() -> bool {
    true
}

fn default_low() -> u8 {
    20
}

fn default_dnd_start() -> String {
    "23:00".to_owned()
}

fn default_dnd_end() -> String {
    "08:00".to_owned()
}

fn default_min_severity() -> String {
    "info".to_owned()
}

fn default_hotkey_accel() -> String {
    "Alt+Space".to_owned()
}

fn default_hotkey_target() -> String {
    "mini".to_owned()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchPreferences {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_low")]
    pub low: u8,
    #[serde(default = "default_true")]
    pub reset: bool,
    #[serde(default)]
    pub dnd_enabled: bool,
    #[serde(default = "default_dnd_start")]
    pub dnd_start: String,
    #[serde(default = "default_dnd_end")]
    pub dnd_end: String,
    #[serde(default = "default_min_severity")]
    pub min_severity: String,
    #[serde(default = "default_true")]
    pub allow_critical_in_dnd: bool,
}

impl Default for WatchPreferences {
    fn default() -> Self {
        Self {
            enabled: true,
            low: 20,
            reset: true,
            dnd_enabled: false,
            dnd_start: default_dnd_start(),
            dnd_end: default_dnd_end(),
            min_severity: default_min_severity(),
            allow_critical_in_dnd: true,
        }
    }
}

impl WatchPreferences {
    fn to_quota_watch(&self) -> Settings {
        Settings {
            enabled: self.enabled,
            low: self.low,
            reset: self.reset,
        }
    }

    fn normalize(&mut self) {
        if !matches!(self.low, 10 | 20 | 30) {
            self.low = 20;
        }
        self.dnd_start = parse_hhmm(&self.dnd_start)
            .map(format_hhmm)
            .unwrap_or_else(default_dnd_start);
        self.dnd_end = parse_hhmm(&self.dnd_end)
            .map(format_hhmm)
            .unwrap_or_else(default_dnd_end);
        if !matches!(self.min_severity.as_str(), "info" | "warn" | "critical") {
            self.min_severity = default_min_severity();
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HotkeyPreferences {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_hotkey_accel")]
    pub accelerator: String,
    #[serde(default = "default_hotkey_target")]
    pub target: String,
}

impl Default for HotkeyPreferences {
    fn default() -> Self {
        Self {
            enabled: false,
            accelerator: default_hotkey_accel(),
            target: default_hotkey_target(),
        }
    }
}

impl HotkeyPreferences {
    fn normalize(&mut self) {
        match crate::global_hotkey::parse_accelerator(&self.accelerator) {
            Ok(parsed) => self.accelerator = parsed.canonical,
            Err(_) => {
                self.accelerator = default_hotkey_accel();
                self.enabled = false;
            }
        }
        if !matches!(self.target.as_str(), "mini" | "main") {
            self.target = default_hotkey_target();
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Preferences {
    #[serde(default = "default_true")]
    close_to_tray: bool,
    #[serde(default)]
    guided: bool,
    #[serde(default)]
    watch: WatchPreferences,
    #[serde(default)]
    hotkey: HotkeyPreferences,
    #[serde(default)]
    maximized: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    theme: Option<String>,
    #[serde(default)]
    marks: Map<String, Value>,
    #[serde(default = "default_true")]
    lightweight_mode: bool,
    #[serde(default)]
    dock_pins: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mini_widgets: Option<Value>,
    #[serde(default)]
    mini_drawer_open: bool,
    #[serde(default)]
    onboarding_version: u32,
}

impl Preferences {
    fn normalize(&mut self) {
        self.watch.normalize();
        self.hotkey.normalize();
        if self
            .theme
            .as_deref()
            .is_some_and(|t| !matches!(t, "light" | "dark"))
        {
            self.theme = None;
        }
        if self.guided && self.onboarding_version == 0 {
            self.onboarding_version = 1;
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ShellPatch {
    pub close_to_tray: Option<bool>,
    pub guided: Option<bool>,
    pub onboarding_version: Option<u32>,
    pub login: Option<bool>,
    pub watch: Option<WatchPatch>,
    pub hotkey: Option<HotkeyPatch>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WatchPatch {
    pub enabled: Option<bool>,
    pub low: Option<u8>,
    pub reset: Option<bool>,
    pub dnd_enabled: Option<bool>,
    pub dnd_start: Option<String>,
    pub dnd_end: Option<String>,
    pub min_severity: Option<String>,
    pub allow_critical_in_dnd: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HotkeyPatch {
    pub enabled: Option<bool>,
    pub accelerator: Option<String>,
    pub target: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ReadLine {
    at: String,
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    code: Option<String>,
    automatic: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    quiet: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    count: Option<u32>,
}

#[derive(Default)]
struct History {
    lines: BTreeMap<String, Vec<ReadLine>>,
    dirty: bool,
}

pub struct DesktopShell {
    root: PathBuf,
    preferences: Mutex<Preferences>,
    history: Mutex<History>,
    login_notified: Mutex<HashSet<String>>,
    notice_cooldowns: Mutex<HashMap<String, i64>>,
    notices: bool,
    startup: Option<StartupRegistration>,
    wake: Notify,
    closed: AtomicBool,
}

impl DesktopShell {
    pub fn open(root: &Path, has_accounts: bool, notices: bool) -> Self {
        let shell_file = root.join("desktop-shell.json");
        let saved: Option<Preferences> = read_owned(&shell_file, 256 * 1024);
        let preferences = match saved {
            Some(mut prefs) => {
                // Per-field tolerant normalization so an unexpected value in one field
                // never discards the rest of the user's persisted shell preferences.
                prefs.normalize();
                prefs
            }
            None => {
                // `has_accounts` indicates existing Helm saved quota connections (NOT external CLI presence).
                // Legacy v0.1.9 users who already connected Helm accounts without touching shell prefs
                // must NOT be re-interrupted on upgrade; genuinely fresh installs (`!has_accounts`) always onboard.
                Preferences {
                    close_to_tray: true,
                    guided: has_accounts,
                    watch: WatchPreferences::default(),
                    hotkey: HotkeyPreferences::default(),
                    maximized: false,
                    theme: None,
                    marks: Map::new(),
                    lightweight_mode: true,
                    dock_pins: Vec::new(),
                    mini_widgets: None,
                    mini_drawer_open: false,
                    onboarding_version: if has_accounts { 1 } else { 0 },
                }
            }
        };
        let mut lines: BTreeMap<String, Vec<ReadLine>> =
            read_owned(&root.join("read-history.json"), 512 * 1024).unwrap_or_default();
        lines.retain(|id, rows| {
            valid_id(id)
                && rows.len() <= KEEP
                && rows.iter().all(|line| {
                    line.code.as_deref().is_none_or(valid_code)
                        && quota_engine::resource_contract::instant(&json!(line.at)).is_some()
                })
        });
        Self {
            root: root.to_owned(),
            preferences: Mutex::new(preferences),
            history: Mutex::new(History {
                lines,
                ..History::default()
            }),
            login_notified: Mutex::new(HashSet::new()),
            notice_cooldowns: Mutex::new(HashMap::new()),
            notices,
            startup: if notices {
                std::env::current_exe()
                    .ok()
                    .and_then(|file| StartupRegistration::new(&file))
                    .inspect(|reg| reg.migrate_legacy_sibling())
            } else {
                None
            },
            wake: Notify::new(),
            closed: AtomicBool::new(false),
        }
    }

    pub fn hotkey(&self) -> HotkeyPreferences {
        self.preferences
            .lock()
            .map_or_else(|_| HotkeyPreferences::default(), |prefs| prefs.hotkey.clone())
    }

    pub fn close_to_tray(&self) -> bool {
        self.preferences
            .lock()
            .map_or(true, |prefs| prefs.close_to_tray)
    }

    pub fn maximized(&self) -> bool {
        self.preferences.lock().is_ok_and(|prefs| prefs.maximized)
    }

    pub fn theme(&self) -> Option<String> {
        self.preferences
            .lock()
            .ok()
            .and_then(|prefs| prefs.theme.clone())
    }

    pub fn lightweight_mode(&self) -> bool {
        self.preferences
            .lock()
            .map_or(true, |prefs| prefs.lightweight_mode)
    }

    pub fn set_lightweight_mode(&self, enabled: bool) -> Result<bool, String> {
        let mut prefs = self.preferences.lock().map_err(|_| "SHELL_STATE_UNAVAILABLE")?;
        if self.closed.load(Ordering::Acquire) {
            return Err("SHELL_STATE_UNAVAILABLE".to_owned());
        }
        if prefs.lightweight_mode == enabled {
            return Ok(enabled);
        }
        let prev = prefs.lightweight_mode;
        prefs.lightweight_mode = enabled;
        if self.save_preferences(&prefs).is_err() {
            prefs.lightweight_mode = prev;
            return Err("SHELL_STORAGE_FAILED".to_owned());
        }
        Ok(enabled)
    }

    pub fn dock_pins(&self) -> Vec<String> {
        self.preferences
            .lock()
            .map_or_else(|_| Vec::new(), |prefs| prefs.dock_pins.clone())
    }

    pub fn set_dock_pins(&self, pins: Vec<String>) -> Result<Vec<String>, String> {
        let mut clean = Vec::new();
        for key in pins {
            let trimmed = key.trim();
            if !trimmed.is_empty()
                && trimmed.len() <= 160
                && !clean.iter().any(|existing: &String| existing == trimmed)
            {
                clean.push(trimmed.to_owned());
                if clean.len() == 2 {
                    break;
                }
            }
        }
        let mut prefs = self.preferences.lock().map_err(|_| "SHELL_STATE_UNAVAILABLE")?;
        if self.closed.load(Ordering::Acquire) {
            return Err("SHELL_STATE_UNAVAILABLE".to_owned());
        }
        if prefs.dock_pins == clean {
            return Ok(clean);
        }
        let prev = std::mem::replace(&mut prefs.dock_pins, clean.clone());
        if self.save_preferences(&prefs).is_err() {
            prefs.dock_pins = prev;
            return Err("SHELL_STORAGE_FAILED".to_owned());
        }
        Ok(clean)
    }

    #[allow(dead_code)]
    pub fn mini_drawer_open(&self) -> bool {
        self.preferences
            .lock()
            .is_ok_and(|prefs| prefs.mini_drawer_open)
    }

    #[allow(dead_code)]
    pub fn set_mini_drawer_open(&self, open: bool) -> Result<bool, String> {
        let mut prefs = self.preferences.lock().map_err(|_| "SHELL_STATE_UNAVAILABLE")?;
        if self.closed.load(Ordering::Acquire) {
            return Err("SHELL_STATE_UNAVAILABLE".to_owned());
        }
        if prefs.mini_drawer_open == open {
            return Ok(open);
        }
        let prev = prefs.mini_drawer_open;
        prefs.mini_drawer_open = open;
        if self.save_preferences(&prefs).is_err() {
            prefs.mini_drawer_open = prev;
            return Err("SHELL_STORAGE_FAILED".to_owned());
        }
        Ok(open)
    }

    #[allow(dead_code)]
    pub fn mini_widgets(&self) -> Option<Value> {
        self.preferences
            .lock()
            .ok()
            .and_then(|prefs| prefs.mini_widgets.clone())
    }

    pub fn set_mini_widgets(&self, layout: Value) -> Result<Value, String> {
        let serialized = serde_json::to_string(&layout).map_err(|_| "SHELL_STORAGE_FAILED")?;
        if serialized.len() > 16 * 1024 {
            return Err("SHELL_STORAGE_FAILED".to_owned());
        }
        let mut prefs = self.preferences.lock().map_err(|_| "SHELL_STATE_UNAVAILABLE")?;
        if self.closed.load(Ordering::Acquire) {
            return Err("SHELL_STATE_UNAVAILABLE".to_owned());
        }
        let prev = prefs.mini_widgets.replace(layout.clone());
        if self.save_preferences(&prefs).is_err() {
            prefs.mini_widgets = prev;
            return Err("SHELL_STORAGE_FAILED".to_owned());
        }
        Ok(layout)
    }

    pub fn remember_theme(&self, theme: &str) -> Result<(), String> {
        let next = match theme {
            "light" | "dark" => Some(theme.to_owned()),
            "system" => None,
            _ => return Err("WINDOW_ACTION_REJECTED".to_owned()),
        };
        let mut prefs = self.preferences.lock().map_err(|_| "SHELL_STATE_UNAVAILABLE")?;
        if prefs.theme == next || self.closed.load(Ordering::Acquire) {
            return Ok(());
        }
        let previous = std::mem::replace(&mut prefs.theme, next);
        if self.save_preferences(&prefs).is_err() {
            prefs.theme = previous;
            return Err("SHELL_STORAGE_FAILED".to_owned());
        }
        Ok(())
    }

    pub fn remember_maximized(&self, maximized: bool) -> Result<(), String> {
        let mut prefs = self.preferences.lock().map_err(|_| "SHELL_STATE_UNAVAILABLE")?;
        if prefs.maximized == maximized || self.closed.load(Ordering::Acquire) {
            return Ok(());
        }
        let previous = prefs.maximized;
        prefs.maximized = maximized;
        if self.save_preferences(&prefs).is_err() {
            prefs.maximized = previous;
            return Err("SHELL_STORAGE_FAILED".to_owned());
        }
        Ok(())
    }

    fn snapshot(&self, tray: bool) -> Result<Value, String> {
        let prefs = self
            .preferences
            .lock()
            .map_err(|_| "SHELL_STATE_UNAVAILABLE")?;
        let open = self.startup.as_ref().and_then(|startup| startup.enabled().ok());
        Ok(
            json!({"tray":tray,"closeToTray":prefs.close_to_tray,"guided":prefs.guided,
            "onboardingVersion":prefs.onboarding_version,
            "needsOnboarding":!prefs.guided && prefs.onboarding_version == 0,
            "notices":self.notices,"login":{"available":open.is_some(),"open":open.unwrap_or(false)},"watch":prefs.watch,
            "hotkey":prefs.hotkey,
            "lows":[10,20,30]}),
        )
    }

    fn save_preferences(&self, prefs: &Preferences) -> io::Result<()> {
        let data = serde_json::to_value(prefs)?;
        atomic(&self.root.join("desktop-shell.json"), &data, false)
    }

    fn preview_hotkey_patch(&self, patch: Option<&HotkeyPatch>) -> Result<Option<HotkeyPreferences>, String> {
        let Some(hp) = patch else {
            return Ok(None);
        };
        let prefs = self
            .preferences
            .lock()
            .map_err(|_| "SHELL_STATE_UNAVAILABLE")?;
        let mut next = prefs.hotkey.clone();
        if let Some(enabled) = hp.enabled {
            next.enabled = enabled;
        }
        if let Some(ref accel) = hp.accelerator {
            let parsed = crate::global_hotkey::parse_accelerator(accel).map_err(str::to_owned)?;
            next.accelerator = parsed.canonical;
        }
        if let Some(ref target) = hp.target {
            if matches!(target.as_str(), "mini" | "main") {
                next.target = target.clone();
            }
        }
        Ok(Some(next))
    }

    fn update(&self, patch: ShellPatch) -> Result<(), String> {
        let mut prefs = self
            .preferences
            .lock()
            .map_err(|_| "SHELL_STATE_UNAVAILABLE")?;
        if self.closed.load(Ordering::Acquire) {
            return Err("SHELL_STATE_UNAVAILABLE".to_owned());
        }
        let startup = patch.login
            .map(|enabled| self.startup.as_ref().map(|startup| (startup, enabled)).ok_or("SHELL_LOGIN_UNAVAILABLE"))
            .transpose()?;
        let guided = patch.guided.unwrap_or(prefs.guided);
        let onboarding_version = match patch.onboarding_version {
            Some(v) => v,
            None if guided && prefs.onboarding_version == 0 => CURRENT_ONBOARDING_VERSION,
            None => prefs.onboarding_version,
        };
        let mut next = Preferences {
            close_to_tray: patch.close_to_tray.unwrap_or(prefs.close_to_tray),
            guided,
            watch: prefs.watch.clone(),
            hotkey: prefs.hotkey.clone(),
            maximized: prefs.maximized,
            theme: prefs.theme.clone(),
            marks: std::mem::take(&mut prefs.marks),
            lightweight_mode: prefs.lightweight_mode,
            dock_pins: prefs.dock_pins.clone(),
            mini_widgets: prefs.mini_widgets.clone(),
            mini_drawer_open: prefs.mini_drawer_open,
            onboarding_version,
        };
        if let Some(watch) = patch.watch {
            next.watch.enabled = watch.enabled.unwrap_or(next.watch.enabled);
            next.watch.reset = watch.reset.unwrap_or(next.watch.reset);
            if let Some(low) = watch.low.filter(|low| matches!(low, 10 | 20 | 30)) {
                next.watch.low = low;
            }
            if let Some(dnd) = watch.dnd_enabled {
                next.watch.dnd_enabled = dnd;
            }
            if let Some(ref start) = watch.dnd_start {
                if let Some(mins) = parse_hhmm(start) {
                    next.watch.dnd_start = format_hhmm(mins);
                }
            }
            if let Some(ref end) = watch.dnd_end {
                if let Some(mins) = parse_hhmm(end) {
                    next.watch.dnd_end = format_hhmm(mins);
                }
            }
            if let Some(ref sev) = watch.min_severity {
                if matches!(sev.as_str(), "info" | "warn" | "critical") {
                    next.watch.min_severity = sev.clone();
                }
            }
            if let Some(allow_crit) = watch.allow_critical_in_dnd {
                next.watch.allow_critical_in_dnd = allow_crit;
            }
        }
        if let Some(hp) = patch.hotkey {
            if let Some(enabled) = hp.enabled {
                next.hotkey.enabled = enabled;
            }
            if let Some(ref accel) = hp.accelerator {
                if let Ok(parsed) = crate::global_hotkey::parse_accelerator(accel) {
                    next.hotkey.accelerator = parsed.canonical;
                }
            }
            if let Some(ref target) = hp.target {
                if matches!(target.as_str(), "mini" | "main") {
                    next.hotkey.target = target.clone();
                }
            }
        }
        if self.save_preferences(&next).is_err() {
            prefs.marks = next.marks;
            return Err("SHELL_STORAGE_FAILED".to_owned());
        }
        if let Some((startup, enabled)) = startup {
            if startup.set(enabled).is_err() {
                prefs.marks = next.marks;
                self.save_preferences(&prefs).map_err(|_| "SHELL_STORAGE_FAILED")?;
                return Err("SHELL_LOGIN_UNAVAILABLE".to_owned());
            }
        }
        *prefs = next;
        drop(prefs);
        self.wake.notify_one();
        Ok(())
    }

    fn record(&self, id: &str, code: Option<&str>, automatic: bool, quiet: bool) {
        if !valid_id(id) {
            return;
        }
        let Ok(mut history) = self.history.lock() else {
            return;
        };
        if self.closed.load(Ordering::Acquire) {
            return;
        }
        let code = code.map(|code| {
            if valid_code(code) {
                code
            } else {
                "PROVIDER_REQUEST_FAILED"
            }
        });
        let list = history.lines.entry(id.to_owned()).or_default();
        let at = iso_from_ms(now_ms());
        if let Some(last) = list.last_mut().filter(|line| line.code.as_deref() == code) {
            last.at = at;
            last.count = Some(last.count.unwrap_or(1).saturating_add(1));
        } else {
            list.push(ReadLine {
                at,
                ok: code.is_none(),
                code: code.map(str::to_owned),
                automatic,
                quiet: quiet.then_some(true),
                count: None,
            });
            if list.len() > KEEP {
                list.remove(0);
            }
        }
        history.dirty = true;
        self.wake.notify_one();
    }

    fn read_lines(&self, id: &str) -> Result<Vec<Value>, String> {
        let history = self.history.lock().map_err(|_| "SHELL_STATE_UNAVAILABLE")?;
        Ok(history
            .lines
            .get(id)
            .into_iter()
            .flatten()
            .rev()
            .map(|line| {
                let mut row = json!(line);
                row["message"] = json!(line.code.as_deref().map(message));
                row
            })
            .collect())
    }

    fn flush_history(&self) {
        let Ok(mut history) = self.history.lock() else {
            return;
        };
        if history.dirty
            && atomic(
                &self.root.join("read-history.json"),
                &json!(history.lines),
                false,
            )
            .is_ok()
        {
            history.dirty = false;
        }
    }

    fn should_deliver_notice(
        &self,
        watch: &WatchPreferences,
        source_key: &str,
        severity: &str,
        now: i64,
        local_minutes: u16,
    ) -> bool {
        if severity_rank(severity) < severity_rank(&watch.min_severity) {
            return false;
        }
        if watch.dnd_enabled && is_in_dnd_window(local_minutes, &watch.dnd_start, &watch.dnd_end) {
            if !(severity == "critical" && watch.allow_critical_in_dnd) {
                return false;
            }
        }
        if let Ok(mut map) = self.notice_cooldowns.lock() {
            if let Some(&last_at) = map.get(source_key) {
                if now.saturating_sub(last_at) < NOTICE_COOLDOWN_MS {
                    return false;
                }
            }
            if map.len() > 128 {
                map.retain(|_, ts| now.saturating_sub(*ts) < NOTICE_COOLDOWN_MS);
            }
            map.insert(source_key.to_owned(), now);
        }
        true
    }

    fn notices(&self, accounts: &[Value]) -> Result<Vec<quota_watch::Notice>, String> {
        let now = now_ms();
        let local_min = local_minutes_of_day(now);
        let mut prefs = self
            .preferences
            .lock()
            .map_err(|_| "SHELL_STATE_UNAVAILABLE")?;
        let watch = prefs.watch.clone();
        let rows = quota_watch::window_rows(accounts);
        let evaluated = quota_watch::evaluate(&rows, &prefs.marks, watch.to_quota_watch(), now);
        if prefs.marks != evaluated.marks {
            prefs.marks = evaluated.marks;
            let _ = self.save_preferences(&prefs);
        }
        drop(prefs);
        let mut raw_notices: Vec<(String, &'static str, quota_watch::Notice)> = Vec::new();
        if watch.enabled {
            for notice in evaluated.notices {
                let sev = classify_quota_notice_severity(&notice);
                let key = format!(
                    "quota:{}:{}:{}",
                    notice.kind,
                    notice.agent.as_deref().unwrap_or("all"),
                    notice.title
                );
                raw_notices.push((key, sev, notice));
            }
        }
        let mut seen = self
            .login_notified
            .lock()
            .map_err(|_| "SHELL_STATE_UNAVAILABLE")?;
        let relogin: HashSet<_> = accounts
            .iter()
            .filter(|row| row["status"] == "login-required")
            .filter_map(|row| row["id"].as_str())
            .filter(|id| valid_id(id))
            .map(str::to_owned)
            .collect();
        // Clear per-account relogin cooldowns once an account recovers so a later expiration notifies again.
        if let Ok(mut map) = self.notice_cooldowns.lock() {
            map.retain(|k, _| {
                if let Some(id) = k.strip_prefix("quota:login:") {
                    relogin.contains(id)
                } else {
                    true
                }
            });
        }
        let mut newly_expired: Vec<&String> = relogin.iter().filter(|id| !seen.contains(*id)).collect();
        newly_expired.sort();
        let mut login_notice_emit = false;
        if watch.enabled && !newly_expired.is_empty() {
            for id in &newly_expired {
                let per_account_key = format!("quota:login:{id}");
                if self.should_deliver_notice(&watch, &per_account_key, "critical", now, local_min) {
                    login_notice_emit = true;
                }
            }
        }
        *seen = relogin;

        let mut filtered: Vec<quota_watch::Notice> = raw_notices
            .into_iter()
            .filter(|(key, sev, _)| {
                self.should_deliver_notice(&watch, key, sev, now, local_min)
            })
            .map(|(_, _, n)| n)
            .collect();
        if login_notice_emit {
            filtered.push(quota_watch::Notice {
                kind: "login",
                title: "额度连接需要登录".to_owned(),
                body: "打开 Helm 查看需要重新登录的连接。".to_owned(),
                agent: None,
            });
        }
        Ok(quota_watch::bundled(filtered))
    }

    pub fn close(&self) {
        self.closed.store(true, Ordering::Release);
        self.wake.notify_one();
        self.flush_history();
    }
}

fn parse_hhmm(raw: &str) -> Option<u16> {
    let mut parts = raw.trim().split(':');
    let h: u16 = parts.next()?.parse().ok()?;
    let m: u16 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || h > 23 || m > 59 {
        return None;
    }
    Some(h * 60 + m)
}

fn format_hhmm(mins: u16) -> String {
    format!("{:02}:{:02}", (mins / 60).min(23), mins % 60)
}

fn is_in_dnd_window(now_minutes: u16, start: &str, end: &str) -> bool {
    let (Some(s), Some(e)) = (parse_hhmm(start), parse_hhmm(end)) else {
        return false;
    };
    if s == e {
        return false;
    }
    if s < e {
        now_minutes >= s && now_minutes < e
    } else {
        now_minutes >= s || now_minutes < e
    }
}

fn severity_rank(level: &str) -> u8 {
    match level {
        "critical" => 2,
        "warn" => 1,
        _ => 0,
    }
}

fn classify_quota_notice_severity(notice: &quota_watch::Notice) -> &'static str {
    match notice.kind {
        "login" => "critical",
        "low" if notice.title.contains("只剩 0%") => "critical",
        "low" => "warn",
        _ => "info",
    }
}

/// Unified desktop notification gateway enforcing DND schedule, minimum severity,
/// and 15-minute per-source cooldown across both quota watch and governance alerts.
#[cfg(feature = "workbench-extensions")]
pub fn send_app_notice(
    app: &AppHandle,
    source_key: &str,
    severity: &str,
    title: String,
    body: String,
) -> bool {
    let Some(shell) = app.try_state::<DesktopShell>() else {
        return false;
    };
    if !shell.notices || shell.closed.load(Ordering::Acquire) {
        return false;
    }
    let watch = match shell.preferences.lock() {
        Ok(prefs) => prefs.watch.clone(),
        Err(_) => return false,
    };
    let now = now_ms();
    let local_min = local_minutes_of_day(now);
    if !shell.should_deliver_notice(&watch, source_key, severity, now, local_min) {
        return false;
    }
    app.notification()
        .builder()
        .title(title)
        .body(body)
        .show()
        .is_ok()
}

fn valid_id(id: &str) -> bool {
    id.len() == 36
        && id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte) || byte == b'-')
}

fn valid_code(code: &str) -> bool {
    code.len() <= 64
        && (code.starts_with("PROVIDER_")
            || code.starts_with("CODEX_")
            || matches!(
                code,
                "LOGIN_REQUIRED" | "RATE_LIMITED" | "SYSTEM_CREDENTIAL_STORE_REQUIRED"
            ))
        && code
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
}

fn read_owned<T: serde::de::DeserializeOwned>(path: &Path, limit: usize) -> Option<T> {
    usage_engine::fs_safe::read_bounded_json(path, limit)
}

pub fn start(app: &AppHandle) -> Result<(), Box<dyn std::error::Error>> {
    if app.state::<DesktopShell>().notices {
        let owner = app.clone();
        app.notification().on_action(move |event| {
            if event.action_id() == "tap"
                && !owner.state::<DesktopShell>().closed.load(Ordering::Acquire)
            {
                schedule_open_command(&owner, Some("show-quota".to_owned()));
            }
        })?;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let shell = app.state::<DesktopShell>();
        while !shell.closed.load(Ordering::Acquire) {
            tokio::select! {
                _ = shell.wake.notified() => tokio::time::sleep(Duration::from_millis(1500)).await,
                _ = tokio::time::sleep(Duration::from_secs(60)) => {}
            }
            if shell.closed.load(Ordering::Acquire) {
                return;
            }
            let owned = app.clone();
            let _ = tauri::async_runtime::spawn_blocking(move || {
                let shell = owned.state::<DesktopShell>();
                shell.flush_history();
                if !shell.notices || shell.closed.load(Ordering::Acquire) {
                    return;
                }
                let Some(accounts) = read_quota_accounts(&owned) else {
                    return;
                };
                let Ok(notices) = shell.notices(&accounts) else {
                    return;
                };
                for notice in notices {
                    if shell.closed.load(Ordering::Acquire) {
                        break;
                    }
                    if owned
                        .notification()
                        .builder()
                        .title(notice.title)
                        .body(notice.body)
                        .show()
                        .is_err()
                    {
                        eprintln!("SHELL_NOTIFICATION_FAILED");
                    }
                }
            })
            .await;
        }
    });
    Ok(())
}

pub fn changed(app: &AppHandle) {
    if let Some(shell) = app.try_state::<DesktopShell>() {
        if shell.notices {
            shell.wake.notify_one();
        }
    }
}

pub fn notify_quota_changed(app: &AppHandle) {
    changed(app);
    emit_quota_events(app);
}

pub fn notify_quota_delta(app: &AppHandle, delta: Value) {
    changed(app);
    emit_quota_delta(app, delta);
}

pub fn record_read(app: &AppHandle, id: &str, code: Option<&str>, automatic: bool) {
    if let Some(shell) = app.try_state::<DesktopShell>() {
        shell.record(id, code, automatic, false);
    }
}

pub fn record_quiet_read(app: &AppHandle, id: &str, code: &str) {
    if let Some(shell) = app.try_state::<DesktopShell>() {
        shell.record(id, Some(code), true, true);
    }
}

pub fn forget(app: &AppHandle, id: &str) {
    if let Some(shell) = app.try_state::<DesktopShell>() {
        if let Ok(mut history) = shell.history.lock() {
            if history.lines.remove(id).is_some() {
                history.dirty = true;
                shell.wake.notify_one();
            }
        }
    }
}

#[tauri::command]
pub fn shell_get(window: WebviewWindow, shell: State<'_, DesktopShell>) -> Result<Value, String> {
    require_main_window(&window)?;
    shell.snapshot(window.app_handle().tray_by_id(TRAY).is_some())
}

#[tauri::command]
pub async fn shell_set(window: WebviewWindow, patch: ShellPatch) -> Result<Value, String> {
    let app = require_main_window(&window)?;
    tauri::async_runtime::spawn_blocking(move || {
        let shell = app.state::<DesktopShell>();
        let prev_hotkey = shell.hotkey();
        let applied_hotkey = if let Some(next_hotkey) = shell.preview_hotkey_patch(patch.hotkey.as_ref())? {
            if let Some(hotkey) = app.try_state::<crate::global_hotkey::GlobalHotkey>() {
                hotkey.apply(next_hotkey.enabled, &next_hotkey.accelerator)?;
                true
            } else {
                false
            }
        } else {
            false
        };
        if let Err(err) = shell.update(patch) {
            if applied_hotkey {
                if let Some(hotkey) = app.try_state::<crate::global_hotkey::GlobalHotkey>() {
                    let _ = hotkey.apply(prev_hotkey.enabled, &prev_hotkey.accelerator);
                }
            }
            return Err(err);
        }
        shell.snapshot(app.tray_by_id(TRAY).is_some())
    })
    .await
    .map_err(|_| "SHELL_STORAGE_FAILED".to_owned())?
}

#[tauri::command]
pub fn shell_read_history(
    window: WebviewWindow,
    shell: State<'_, DesktopShell>,
    id: String,
) -> Result<Vec<Value>, String> {
    require_main_window(&window)?;
    if id.len() > 64 {
        return Err("ACCOUNT_NOT_FOUND".to_owned());
    }
    shell.read_lines(&id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_preferences_and_history_round_trip_with_bounded_projection(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let shell = DesktopShell::open(root.path(), false, false);
        assert!(!shell.maximized());
        assert_eq!(shell.theme(), None);
        shell.remember_maximized(true)?;
        shell.remember_theme("dark")?;
        assert_eq!(shell.theme().as_deref(), Some("dark"));
        shell.remember_theme("system")?;
        assert_eq!(shell.theme(), None);
        shell.remember_theme("dark")?;
        assert_eq!(shell.theme().as_deref(), Some("dark"));
        assert!(shell.remember_theme("invalid").is_err());
        let id = "bbbf92ff-e719-4c48-9614-2faa1a675dbd";
        shell.update(serde_json::from_value(
            json!({"closeToTray":false,"guided":true,"watch":{"low":30}}),
        )?)?;
        shell.record(id, None, false, false);
        shell.record(id, None, true, false);
        shell.record(id, Some("private server error"), true, true);
        shell.close();

        let saved = DesktopShell::open(root.path(), false, false);
        assert!(!saved.close_to_tray());
        assert!(saved.maximized());
        assert_eq!(saved.theme().as_deref(), Some("dark"));
        let state = saved.snapshot(true)?;
        assert_eq!(state["guided"], true);
        assert_eq!(state["onboardingVersion"], CURRENT_ONBOARDING_VERSION);
        assert_eq!(state["needsOnboarding"], false);
        assert_eq!(state["watch"]["low"], 30);
        let lines = saved.read_lines(id)?;
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0]["code"], "PROVIDER_REQUEST_FAILED");
        assert_eq!(lines[0]["automatic"], true);
        assert_eq!(lines[1]["count"], 2);
        assert_eq!(lines[1]["automatic"], false);
        assert!(saved.read_lines("../read-history.json")?.is_empty());
        Ok(())
    }

    #[test]
    fn relogin_notice_is_transition_based_and_contains_no_account_labels(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let shell = DesktopShell::open(root.path(), true, false);
        let account = json!({"id":"bbbf92ff-e719-4c48-9614-2faa1a675dbd","alias":"Synthetic private label","status":"login-required"});
        let notices = shell.notices(std::slice::from_ref(&account))?;
        assert_eq!(notices.len(), 1);
        assert!(!serde_json::to_string(&notices)?.contains("Synthetic private"));
        assert!(shell.notices(std::slice::from_ref(&account))?.is_empty());
        assert!(shell.notices(&[])?.is_empty());
        assert_eq!(shell.notices(&[account])?.len(), 1);
        Ok(())
    }

    #[test]
    fn mini_window_preferences_round_trip_and_enforce_bounds(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let shell = DesktopShell::open(root.path(), true, false);
        assert!(shell.lightweight_mode());
        assert!(shell.dock_pins().is_empty());
        assert!(!shell.mini_drawer_open());
        assert!(shell.mini_widgets().is_none());

        assert!(!shell.set_lightweight_mode(false)?);
        let pins = shell.set_dock_pins(vec![
            "  ".to_owned(),
            "cx/main/5h".to_owned(),
            "cx/main/5h".to_owned(),
            "cx/main/weekly".to_owned(),
            "ag/main/weekly".to_owned(),
        ])?;
        assert_eq!(pins, vec!["cx/main/5h", "cx/main/weekly"]);
        assert!(shell.set_mini_drawer_open(true)?);
        let layout = json!({"version":1,"cards":[{"id":"cost.month","size":"S"}]});
        assert_eq!(shell.set_mini_widgets(layout.clone())?, layout);
        let oversized = json!({"blob":"x".repeat(20_000)});
        assert!(shell.set_mini_widgets(oversized).is_err());
        shell.close();

        let reopened = DesktopShell::open(root.path(), true, false);
        assert!(!reopened.lightweight_mode());
        assert_eq!(reopened.dock_pins(), vec!["cx/main/5h", "cx/main/weekly"]);
        assert!(reopened.mini_drawer_open());
        assert_eq!(reopened.mini_widgets(), Some(layout));
        Ok(())
    }

    #[test]
    fn fresh_install_needs_onboarding_while_upgrading_existing_accounts_does_not(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        // Fresh install (no desktop-shell.json and no saved Helm accounts) must trigger onboarding.
        let fresh = DesktopShell::open(root.path(), false, false);
        let s0 = fresh.snapshot(true)?;
        assert_eq!(s0["needsOnboarding"], true);
        assert_eq!(s0["onboardingVersion"], 0);
        fresh.update(serde_json::from_value(
            json!({"guided": true, "onboardingVersion": CURRENT_ONBOARDING_VERSION}),
        )?)?;
        let s1 = fresh.snapshot(true)?;
        assert_eq!(s1["needsOnboarding"], false);
        assert_eq!(s1["onboardingVersion"], CURRENT_ONBOARDING_VERSION);

        // Existing v0.1.9 user who already connected Helm accounts but never wrote desktop-shell.json
        // must NOT be re-interrupted on upgrade.
        let upgrade_root = tempfile::tempdir()?;
        let upgraded = DesktopShell::open(upgrade_root.path(), true, false);
        let u0 = upgraded.snapshot(true)?;
        assert_eq!(u0["needsOnboarding"], false);
        assert_eq!(u0["guided"], true);
        assert_eq!(u0["onboardingVersion"], 1);
        Ok(())
    }

    #[test]
    fn dnd_schedule_severity_cooldown_and_tolerant_load() -> Result<(), Box<dyn std::error::Error>> {
        assert!(is_in_dnd_window(23 * 60 + 30, "23:00", "08:00"));
        assert!(is_in_dnd_window(7 * 60 + 59, "23:00", "08:00"));
        assert!(!is_in_dnd_window(8 * 60, "23:00", "08:00"));
        assert!(is_in_dnd_window(12 * 60 + 15, "12:00", "14:00"));
        assert!(!is_in_dnd_window(14 * 60, "12:00", "14:00"));

        let root = tempfile::tempdir()?;
        // Corrupt single field (watch.low=99, theme="neon") must NOT discard guided=true & hotkey.
        std::fs::write(
            root.path().join("desktop-shell.json"),
            r#"{"closeToTray":false,"guided":true,"theme":"neon","watch":{"enabled":true,"low":99,"reset":true,"dndEnabled":true,"dndStart":"23:00","dndEnd":"08:00","minSeverity":"warn","allowCriticalInDnd":true},"hotkey":{"enabled":true,"accelerator":"ctrl+shift+h","target":"main"}}"#,
        )?;
        let shell = DesktopShell::open(root.path(), false, false);
        assert!(!shell.close_to_tray());
        assert_eq!(shell.theme(), None);
        let snap = shell.snapshot(true)?;
        assert_eq!(snap["guided"], true);
        assert_eq!(snap["watch"]["low"], 20);
        assert_eq!(snap["watch"]["dndEnabled"], true);
        assert_eq!(snap["watch"]["minSeverity"], "warn");
        assert_eq!(snap["hotkey"]["accelerator"], "Ctrl+Shift+H");
        assert_eq!(snap["hotkey"]["target"], "main");

        let watch = shell.preferences.lock().unwrap().watch.clone();
        // During DND (23:30): warn blocked, critical allowed once then cooled down for 15 min.
        assert!(!shell.should_deliver_notice(&watch, "k1", "warn", 1_000_000, 23 * 60 + 30));
        assert!(shell.should_deliver_notice(&watch, "k2", "critical", 1_000_000, 23 * 60 + 30));
        assert!(!shell.should_deliver_notice(&watch, "k2", "critical", 1_000_000 + 60_000, 23 * 60 + 30));
        assert!(shell.should_deliver_notice(&watch, "k2", "critical", 1_000_000 + NOTICE_COOLDOWN_MS, 23 * 60 + 30));
        // Outside DND (10:00): info blocked by minSeverity="warn", warn allowed.
        assert!(!shell.should_deliver_notice(&watch, "k3", "info", 1_000_000, 10 * 60));
        assert!(shell.should_deliver_notice(&watch, "k3", "warn", 1_000_000, 10 * 60));

        // Unpadded HH:MM normalizes to padded "09:05", and watch.enabled=false still allows
        // global should_deliver_notice (used by governance circuit-breaker alerts).
        shell.update(serde_json::from_value(json!({
            "watch": { "enabled": false, "dndStart": "9:5", "dndEnd": "7:0" }
        }))?)?;
        let snap2 = shell.snapshot(true)?;
        assert_eq!(snap2["watch"]["dndStart"], "09:05");
        assert_eq!(snap2["watch"]["dndEnd"], "07:00");
        let watch2 = shell.preferences.lock().unwrap().watch.clone();
        assert!(shell.should_deliver_notice(&watch2, "gov-breaker:p1", "critical", 2_000_000, 10 * 60));

        // Second distinct account entering login-required shortly after first still emits alert.
        let multi_root = tempfile::tempdir()?;
        let multi = DesktopShell::open(multi_root.path(), true, false);
        let acc_a = json!({"id":"11111111-1111-4111-8111-111111111111","status":"login-required"});
        let acc_b = json!({"id":"22222222-2222-4222-8222-222222222222","status":"login-required"});
        assert_eq!(multi.notices(std::slice::from_ref(&acc_a))?.len(), 1);
        assert_eq!(multi.notices(&[acc_a, acc_b])?.len(), 1);
        Ok(())
    }
}
