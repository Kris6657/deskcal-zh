//! Tauri commands exposed to the frontend (see src/lib/api.ts) plus shared helpers.
use crate::apple::{self, AppleCreds};
use crate::feed;
use crate::google;
use crate::model::{AccountInfo, CalEvent, EventInput, IcsFeed, Provider, ResponseStatus, Settings, SyncResult, WindowMode};
use crate::state::AppState;
use crate::store;
use crate::tray::TrayItems;
use crate::window_mode;
use chrono::NaiveDate;
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_autostart::ManagerExt as _;
use tauri_plugin_opener::OpenerExt;

// ── helpers shared with the tray ──

pub fn toggle_main_window(app: &AppHandle) {
    let Some(w) = app.get_webview_window("main") else { return };
    match w.is_visible() {
        Ok(true) => {
            let _ = w.hide();
        }
        _ => {
            let _ = w.show();
            let _ = w.set_focus();
        }
    }
}

/// Applies a window mode, persists it, updates the tray checks and notifies the UI.
pub fn apply_window_mode(app: &AppHandle, mode: WindowMode) {
    let Some(w) = app.get_webview_window("main") else { return };
    let _ = w.show();
    if let Err(e) = window_mode::apply(&w, mode) {
        log::error!("window mode {mode:?} failed: {e}");
        return;
    }
    let state = app.state::<AppState>();
    let mut s = state.settings();
    if s.window_mode != mode {
        s.window_mode = mode;
        state.set_settings(s);
    }
    if let Some(items) = app.try_state::<TrayItems>() {
        items.set_mode(mode);
    }
    let _ = app.emit("window-mode-changed", mode);
}

pub fn apply_autostart(app: &AppHandle, enabled: bool) {
    let al = app.autolaunch();
    let r = if enabled { al.enable() } else { al.disable() };
    if let Err(e) = r {
        log::warn!("autostart update failed: {e}");
    }
}

fn accounts_of(state: &AppState) -> Vec<AccountInfo> {
    let a = state.accounts();
    let apple_connected = a.apple_id.is_some() && store::get_secret(store::SECRET_APPLE_PASSWORD).is_some();
    let mut out: Vec<AccountInfo> = a
        .google_accounts
        .iter()
        .map(|g| AccountInfo {
            provider: Provider::Google,
            id: g.id.clone(),
            label: g.email.clone(),
            connected: store::get_secret(&store::google_secret_key(&g.id)).is_some(),
        })
        .collect();
    out.push(AccountInfo {
        provider: Provider::Apple,
        id: "apple".into(),
        label: a.apple_id.clone().unwrap_or_default(),
        connected: apple_connected,
    });
    out.push(AccountInfo {
        provider: Provider::Ics,
        id: "ics".into(),
        label: if a.ics_feeds.is_empty() { String::new() } else { format!("{} 个订阅", a.ics_feeds.len()) },
        connected: !a.ics_feeds.is_empty(),
    });
    out
}

async fn resync_last(app: &AppHandle) -> SyncResult {
    let (s, e) = *app.state::<AppState>().last_range.lock().unwrap();
    crate::sync::sync_range(app, s, e).await
}

/// Resolves (provider, account id, provider-side calendar id) from a CalendarInfo id.
/// Google ids are `google:<accountId>:<calendarId>`; Apple ids are `apple:<url>`.
pub(crate) fn split_calendar_id(calendar_id: &str) -> Result<(Provider, String, String), String> {
    if let Some(rest) = calendar_id.strip_prefix("google:") {
        let (account, cal) = rest
            .split_once(':')
            .ok_or_else(|| "这是旧版日历 ID，请同步后重试。".to_string())?;
        Ok((Provider::Google, account.to_string(), cal.to_string()))
    } else if let Some(rest) = calendar_id.strip_prefix("apple:") {
        Ok((Provider::Apple, "apple".to_string(), rest.to_string()))
    } else if calendar_id.starts_with("ics:") {
        Err("iCal 订阅日历为只读。".into())
    } else {
        Err(format!("未知日历：{calendar_id}"))
    }
}

pub(crate) async fn google_access_token(state: &AppState, account_id: &str) -> Result<String, String> {
    let refresh = store::get_secret(&store::google_secret_key(account_id))
        .ok_or("找不到此 Google 账号的登录信息，请在设置中重新登录。")?;
    let s = state.settings();
    crate::sync::google_token(state, &state.http, &s.google.client_id, &s.google.client_secret, account_id, &refresh)
        .await
}

pub(crate) fn apple_creds(state: &AppState) -> Result<AppleCreds, String> {
    let a = state.accounts();
    let apple_id = a.apple_id.ok_or("尚未连接 iCloud 账号。")?;
    let password = store::get_secret(store::SECRET_APPLE_PASSWORD).ok_or("找不到 iCloud 的 App 专用密码。")?;
    Ok(AppleCreds { apple_id, password })
}

pub(crate) fn validate_input(input: &EventInput) -> Result<(), String> {
    if input.title.trim().is_empty() {
        return Err("请输入标题。".into());
    }
    let s = crate::vevent::parse_input_when(&input.start, input.all_day)?;
    let e = crate::vevent::parse_input_when(&input.end, input.all_day)?;
    if crate::vevent::when_diff_secs(&s, &e) <= 0 {
        return Err("结束时间必须晚于开始时间。".into());
    }
    Ok(())
}

pub(crate) fn parse_date(s: &str) -> Result<NaiveDate, String> {
    NaiveDate::parse_from_str(s, "%Y-%m-%d").map_err(|e| format!("无效日期「{s}」：{e}"))
}

// ── commands ──

#[tauri::command]
pub fn get_settings(state: State<'_, AppState>) -> Settings {
    state.settings()
}

#[tauri::command]
pub fn save_settings(app: AppHandle, state: State<'_, AppState>, settings: Settings) -> Result<(), String> {
    let prev = state.settings();
    state.set_settings(settings.clone());
    if prev.autostart != settings.autostart {
        apply_autostart(&app, settings.autostart);
    }
    if prev.window_mode != settings.window_mode {
        apply_window_mode(&app, settings.window_mode);
    }
    Ok(())
}

#[tauri::command]
pub fn get_accounts(state: State<'_, AppState>) -> Vec<AccountInfo> {
    accounts_of(&state)
}

#[tauri::command]
pub async fn connect_google(app: AppHandle, state: State<'_, AppState>) -> Result<AccountInfo, String> {
    let s = state.settings();
    let opener = app.clone();
    // Abort any previous pending login, then arm a fresh cancel flag for this one.
    cancel_pending_login(&state);
    state.login_cancel.store(false, std::sync::atomic::Ordering::SeqCst);
    let cancel = state.login_cancel.clone();
    let port_slot = app.clone();
    let result = google::login(
        &state.http,
        &s.google.client_id,
        &s.google.client_secret,
        cancel,
        move |port| {
            *port_slot.state::<AppState>().login_port.lock().unwrap() = Some(port);
        },
        move |url| {
            opener
                .opener()
                .open_url(url, None::<&str>)
                .map_err(|e| format!("无法打开浏览器：{e}"))
        },
    )
    .await;
    *state.login_port.lock().unwrap() = None;
    let result = result?;
    let mut a = state.accounts();
    // Re-linking an already linked email replaces its token instead of duplicating the account.
    let id = match a.google_accounts.iter().find(|g| g.email.eq_ignore_ascii_case(&result.email)) {
        Some(g) => g.id.clone(),
        None => {
            let id = format!("{:x}", chrono::Utc::now().timestamp_millis());
            a.google_accounts.push(crate::model::GoogleAccount { id: id.clone(), email: result.email.clone() });
            id
        }
    };
    store::set_secret(&store::google_secret_key(&id), &result.refresh_token)?;
    state.google_token.lock().unwrap().insert(
        id.clone(),
        google::AccessToken {
            token: result.access_token,
            expires_at: chrono::Utc::now() + chrono::Duration::seconds(result.expires_in - 60),
        },
    );
    state.set_accounts(a);
    Ok(AccountInfo { provider: Provider::Google, id, label: result.email, connected: true })
}

fn cancel_pending_login(state: &AppState) {
    state.login_cancel.store(true, std::sync::atomic::Ordering::SeqCst);
    if let Some(port) = *state.login_port.lock().unwrap() {
        google::cancel_login(port);
    }
}

/// Aborts a Google login that is waiting for the browser (e.g. the user closed the tab).
#[tauri::command]
pub fn cancel_google_login(state: State<'_, AppState>) -> Result<(), String> {
    cancel_pending_login(&state);
    Ok(())
}

#[tauri::command]
pub fn disconnect_google(state: State<'_, AppState>, account_id: String) -> Result<(), String> {
    store::delete_secret(&store::google_secret_key(&account_id));
    state.google_token.lock().unwrap().remove(&account_id);
    let mut a = state.accounts();
    a.google_accounts.retain(|g| g.id != account_id);
    state.set_accounts(a);
    let prefix = format!("google:{account_id}:");
    let mut c = state.cache.lock().unwrap().clone();
    c.calendars.retain(|cal| !cal.id.starts_with(&prefix));
    c.events.retain(|e| !e.calendar_id.starts_with(&prefix));
    state.set_cache(c);
    let mut s = state.settings();
    s.calendars.retain(|k, _| !k.starts_with(&prefix));
    state.set_settings(s);
    Ok(())
}

#[tauri::command]
pub async fn connect_apple(
    state: State<'_, AppState>,
    apple_id: String,
    app_password: String,
) -> Result<AccountInfo, String> {
    let apple_id = apple_id.trim().to_string();
    let password = app_password.trim().replace('-', "").replace(' ', "");
    if apple_id.is_empty() || password.is_empty() {
        return Err("请输入 Apple ID 和 App 专用密码。".into());
    }
    let creds = AppleCreds { apple_id: apple_id.clone(), password: password.clone() };
    let home = apple::discover_home(&state.http, &creds).await?;
    store::set_secret(store::SECRET_APPLE_PASSWORD, &password)?;
    let mut a = state.accounts();
    a.apple_id = Some(apple_id.clone());
    a.apple_home_url = Some(home);
    state.set_accounts(a);
    Ok(AccountInfo { provider: Provider::Apple, id: "apple".into(), label: apple_id, connected: true })
}

#[tauri::command]
pub fn disconnect_apple(state: State<'_, AppState>) -> Result<(), String> {
    store::delete_secret(store::SECRET_APPLE_PASSWORD);
    let mut a = state.accounts();
    a.apple_id = None;
    a.apple_home_url = None;
    state.set_accounts(a);
    let mut c = state.cache.lock().unwrap().clone();
    c.calendars.retain(|cal| cal.provider != Provider::Apple);
    c.events.retain(|e| !e.calendar_id.starts_with("apple:"));
    state.set_cache(c);
    Ok(())
}

#[tauri::command]
pub fn get_cached(state: State<'_, AppState>) -> SyncResult {
    state.cache.lock().unwrap().clone()
}

#[tauri::command]
pub async fn sync_now(app: AppHandle, range_start: String, range_end: String) -> Result<SyncResult, String> {
    let s = parse_date(&range_start)?;
    let e = parse_date(&range_end)?;
    if e <= s {
        return Err("结束日期必须晚于开始日期。".into());
    }
    Ok(crate::sync::sync_range(&app, s, e).await)
}

#[tauri::command]
pub fn set_window_mode(app: AppHandle, mode: WindowMode) -> Result<(), String> {
    apply_window_mode(&app, mode);
    Ok(())
}

#[tauri::command]
pub fn hide_window(app: AppHandle) -> Result<(), String> {
    if let Some(w) = app.get_webview_window("main") {
        w.hide().map_err(|e| format!("无法隐藏窗口：{e}"))?;
    }
    Ok(())
}

// ── event writes ──

#[tauri::command]
pub async fn respond_event(
    state: State<'_, AppState>,
    calendar_id: String,
    remote_id: String,
    response_status: ResponseStatus,
) -> Result<CalEvent, String> {
    let (provider, account, _) = split_calendar_id(&calendar_id)?;
    if provider != Provider::Google {
        return Err("只能回复已连接 Google 账号的日历里的邀请。".into());
    }
    let _guard = state.sync_lock.lock().await;
    let cal = state.cache.lock().unwrap().calendars.iter()
        .find(|c| c.id == calendar_id).cloned()
        .ok_or("找不到日历，请同步后重试。")?;
    let token = google_access_token(&state, &account).await?;
    let updated = google::respond_event(&state.http, &token, &cal, &remote_id, response_status).await?;
    let mut cache = state.cache.lock().unwrap().clone();
    // Preserve the local time/all-day normalization and stable occurrence id.
    let mut result = updated.clone();
    for event in &mut cache.events {
        if event.calendar_id == calendar_id && event.remote_id == remote_id {
            event.attendees = updated.attendees.clone();
            event.organizer = updated.organizer.clone();
            event.attendees_omitted = updated.attendees_omitted;
            event.response_status = updated.response_status;
            event.can_respond = updated.can_respond;
            event.editable = updated.editable;
            result = event.clone();
        }
    }
    state.set_cache(cache);
    // Return the confirmed response immediately; the next sync refreshes other guests too.
    Ok(result)
}

#[tauri::command]
pub async fn create_event(app: AppHandle, state: State<'_, AppState>, input: EventInput) -> Result<SyncResult, String> {
    validate_input(&input)?;
    let guard = state.sync_lock.lock().await;
    let (provider, account, remote_cal) = split_calendar_id(&input.calendar_id)?;
    match provider {
        Provider::Google => {
            let token = google_access_token(&state, &account).await?;
            google::create_event(&state.http, &token, &remote_cal, &input).await?;
        }
        Provider::Apple => {
            let creds = apple_creds(&state)?;
            apple::create_event(&state.http, &creds, &remote_cal, &input).await?;
        }
        Provider::Ics => unreachable!(),
    }
    drop(guard);
    Ok(resync_last(&app).await)
}

#[tauri::command]
pub async fn update_event(
    app: AppHandle,
    state: State<'_, AppState>,
    calendar_id: String,
    remote_id: String,
    input: EventInput,
) -> Result<SyncResult, String> {
    validate_input(&input)?;
    if input.calendar_id != calendar_id {
        return Err("目前无法将日程移到其他日历。".into());
    }
    let guard = state.sync_lock.lock().await;
    let (provider, account, remote_cal) = split_calendar_id(&calendar_id)?;
    match provider {
        Provider::Google => {
            let token = google_access_token(&state, &account).await?;
            google::update_event(&state.http, &token, &remote_cal, &remote_id, &input).await?;
        }
        Provider::Apple => {
            let creds = apple_creds(&state)?;
            apple::update_event(&state.http, &creds, &remote_id, &input).await?;
        }
        Provider::Ics => unreachable!(),
    }
    drop(guard);
    Ok(resync_last(&app).await)
}

#[tauri::command]
pub async fn delete_event(
    app: AppHandle,
    state: State<'_, AppState>,
    calendar_id: String,
    remote_id: String,
) -> Result<SyncResult, String> {
    let guard = state.sync_lock.lock().await;
    let (provider, account, remote_cal) = split_calendar_id(&calendar_id)?;
    match provider {
        Provider::Google => {
            let token = google_access_token(&state, &account).await?;
            google::delete_event(&state.http, &token, &remote_cal, &remote_id).await?;
        }
        Provider::Apple => {
            let creds = apple_creds(&state)?;
            apple::delete_event(&state.http, &creds, &remote_id).await?;
        }
        Provider::Ics => unreachable!(),
    }
    drop(guard);
    Ok(resync_last(&app).await)
}

// ── iCal subscription feeds ──

#[tauri::command]
pub fn list_ics_feeds(state: State<'_, AppState>) -> Vec<IcsFeed> {
    state.accounts().ics_feeds
}

#[tauri::command]
pub async fn add_ics_feed(state: State<'_, AppState>, name: String, url: String) -> Result<IcsFeed, String> {
    let url = feed::normalize_url(&url)?;
    let (cal_name, cal_color) = feed::probe(&state.http, &url).await?;
    let mut a = state.accounts();
    if a.ics_feeds.iter().any(|f| f.url == url) {
        return Err("已添加此订阅。".into());
    }
    let id = format!("{:x}", chrono::Utc::now().timestamp_millis());
    let feed = IcsFeed {
        id,
        name: if name.trim().is_empty() { cal_name.unwrap_or_else(|| "iCal 订阅".into()) } else { name.trim().to_string() },
        url,
        color: cal_color.unwrap_or_default(),
    };
    a.ics_feeds.push(feed.clone());
    state.set_accounts(a);
    Ok(feed)
}

#[tauri::command]
pub fn remove_ics_feed(state: State<'_, AppState>, id: String) -> Result<(), String> {
    let mut a = state.accounts();
    a.ics_feeds.retain(|f| f.id != id);
    state.set_accounts(a);
    let cal_id = feed::calendar_id(&id);
    let mut c = state.cache.lock().unwrap().clone();
    c.calendars.retain(|cal| cal.id != cal_id);
    c.events.retain(|e| e.calendar_id != cal_id);
    state.set_cache(c);
    Ok(())
}

#[tauri::command]
pub fn open_external(app: AppHandle, url: String) -> Result<(), String> {
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return Err("仅支持打开 HTTP 或 HTTPS 链接。".into());
    }
    app.opener().open_url(url, None::<&str>).map_err(|e| format!("无法打开链接：{e}"))
}
