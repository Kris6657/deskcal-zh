//! Calendar operations used by the local CLI bridge.
use crate::{
    apple, google,
    cli_protocol::{Changes, CliError, Command, EditEvent, NewEvent},
    commands::{apple_creds, google_access_token, parse_date, split_calendar_id, validate_input},
    model::{CalEvent, CalendarInfo, EventInput, Provider},
    state::AppState,
    sync::{self, Scope},
};
use chrono::{DateTime, Local, NaiveDate, NaiveTime};
use reqwest::StatusCode;
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager};

impl Changes {
    fn is_empty(&self) -> bool {
        self.title.is_none() && self.start.is_none() && self.end.is_none()
            && self.all_day.is_none() && self.location.is_none()
            && self.description.is_none() && self.reminders.is_none()
    }
}

pub struct ConfirmedWrite {
    pub event_id: Option<String>,
    pub event: Option<CalEvent>,
}

pub fn unknown_write() -> CliError {
    CliError::new("WRITE_STATUS_UNKNOWN", "The calendar service did not confirm the write. Query before retrying.")
}

pub fn read_response_error(status: StatusCode) -> CliError {
    match status {
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN =>
            CliError::new("PERMISSION_DENIED", "The calendar service denied access"),
        StatusCode::NOT_FOUND | StatusCode::GONE =>
            CliError::new("EVENT_NOT_FOUND", "The event is no longer present"),
        StatusCode::CONFLICT | StatusCode::PRECONDITION_FAILED =>
            CliError::new("CONFLICT", "The event changed. Query it again before retrying."),
        _ => CliError::new("PROVIDER_UNAVAILABLE", format!("Calendar service returned HTTP {status}")),
    }
}

pub fn write_response_error(status: StatusCode) -> CliError {
    if status.is_server_error() || status == StatusCode::REQUEST_TIMEOUT {
        return unknown_write();
    }
    if status == StatusCode::BAD_REQUEST || status == StatusCode::UNPROCESSABLE_ENTITY {
        return CliError::new("WRITE_REJECTED", format!("Calendar service rejected the event (HTTP {status})"));
    }
    read_response_error(status)
}

fn argument(message: impl Into<String>) -> CliError {
    CliError::new("INVALID_ARGUMENT", message)
}

fn validate_event(input: &EventInput) -> Result<(), CliError> {
    validate_input(input).map_err(argument)?;
    if input.reminders.iter().any(|minutes| *minutes < 0) {
        return Err(argument("Reminder minutes must be nonnegative"));
    }
    Ok(())
}

pub fn edited_input(current: &CalEvent, edit: &Changes) -> Result<EventInput, CliError> {
    if current.recurring || !current.editable {
        return Err(CliError::new("READ_ONLY_EVENT", "This operation requires an editable single event"));
    }
    if edit.is_empty() {
        return Err(argument("Supply at least one change"));
    }
    let all_day = edit.all_day.unwrap_or(current.all_day);
    if all_day != current.all_day && (edit.start.is_none() || edit.end.is_none()) {
        return Err(argument("Changing allDay requires both start and end"));
    }
    // A title-only update can be applied to an existing zero-duration event without
    // changing its dates or forcing it to accept new default values.
    let edited = EventInput {
        calendar_id: current.calendar_id.clone(),
        title: edit.title.clone().unwrap_or_else(|| current.title.clone()),
        start: edit.start.clone().unwrap_or_else(|| current.start.clone()),
        end: edit.end.clone().unwrap_or_else(|| current.end.clone()),
        all_day,
        location: edit.location.clone().or_else(|| current.location.clone()),
        description: edit.description.clone().or_else(|| current.description.clone()),
        reminders: edit.reminders.clone().unwrap_or_else(|| current.reminders.clone()),
    };
    if edit.title.as_ref().is_some_and(|title| title.trim().is_empty()) {
        return Err(argument("Title cannot be empty"));
    }
    if edit.reminders.as_ref().is_some_and(|reminders| reminders.iter().any(|minutes| *minutes < 0)) {
        return Err(argument("Reminder minutes must be nonnegative"));
    }
    if edit.start.is_some() || edit.end.is_some() {
        let start = crate::vevent::parse_input_when(&edited.start, all_day).map_err(argument)?;
        let end = crate::vevent::parse_input_when(&edited.end, all_day).map_err(argument)?;
        if crate::vevent::when_diff_secs(&start, &end) <= 0 {
            return Err(argument("End must be after start"));
        }
    }
    Ok(edited)
}

fn at_local_date(value: &str) -> Option<(NaiveDate, NaiveTime)> {
    if let Ok(date) = parse_date(value) {
        return Some((date, NaiveTime::MIN));
    }
    let timed = DateTime::parse_from_rfc3339(value).ok()?.with_timezone(&Local);
    Some((timed.date_naive(), timed.time()))
}

fn overlaps(event: &CalEvent, from: NaiveDate, to: NaiveDate) -> bool {
    let (Some(start), Some(end)) = (at_local_date(&event.start), at_local_date(&event.end)) else {
        return false;
    };
    start.0 < to && (start.0 >= from || end > (from, NaiveTime::MIN))
}

fn calendar_json(calendar: &CalendarInfo) -> Value {
    json!({
        "calendarId": calendar.id,
        "name": calendar.name,
        "provider": calendar.provider,
        "canEdit": calendar.can_edit,
    })
}

fn event_json(event: &CalEvent) -> Value {
    json!({
        "calendarId": event.calendar_id,
        "eventId": event.remote_id,
        "occurrenceId": event.id,
        "title": event.title,
        "start": event.start,
        "end": event.end,
        "allDay": event.all_day,
        "location": event.location,
        "description": event.description,
        "reminders": event.reminders,
        "canEdit": event.editable && !event.recurring,
        "recurring": event.recurring,
    })
}

async fn writable_calendar(state: &AppState, id: &str) -> Result<CalendarInfo, CliError> {
    if id.starts_with("ics:") {
        return Err(CliError::new("READ_ONLY_CALENDAR", "Subscribed iCalendar calendars are read-only"));
    }
    split_calendar_id(id).map_err(argument)?;
    let today = Local::now().date_naive();
    let result = sync::fetch_range(state, today, today.succ_opt().unwrap_or(today), Scope::Calendars(Some(id))).await;
    if let Some(calendar) = result.calendars.into_iter().find(|calendar| calendar.id == id) {
        if !calendar.can_edit {
            return Err(CliError::new("READ_ONLY_CALENDAR", "This calendar is read-only"));
        }
        return Ok(calendar);
    }
    if result.errors.is_empty() {
        Err(CliError::new("CALENDAR_NOT_FOUND", "Calendar is not connected in DeskCal"))
    } else {
        Err(CliError::new("PROVIDER_UNAVAILABLE", "Could not reach the selected calendar"))
    }
}

pub async fn dispatch(app: &AppHandle, command: Command) -> Result<Value, CliError> {
    let state = app.state::<AppState>();
    match command {
        Command::CalendarsList => {
            let today = Local::now().date_naive();
            let result = sync::fetch_range(&state, today, today.succ_opt().unwrap_or(today), Scope::Calendars(None)).await;
            let calendars: Vec<_> = result.calendars.iter().map(calendar_json).collect();
            query_response(result, "calendars", calendars)
        }
        Command::EventsList { from, to, calendar_id } => {
            let start = parse_date(&from).map_err(argument)?;
            let end = parse_date(&to).map_err(argument)?;
            if end <= start {
                return Err(argument("--to must be after --from"));
            }
            let result = sync::fetch_range(&state, start, end, Scope::Events(calendar_id.as_deref())).await;
            if calendar_id.is_some() && result.calendars.is_empty() && result.errors.is_empty() {
                return Err(CliError::new("CALENDAR_NOT_FOUND", "Calendar is not connected in DeskCal"));
            }
            let events: Vec<_> = result.events.iter().filter(|event| overlaps(event, start, end)).map(event_json).collect();
            query_response(result, "events", events)
        }
        Command::EventsCreate { input } => create(app, &state, input).await,
        Command::EventsUpdate { input } => update(app, &state, input).await,
    }
}

fn query_response(result: crate::model::SyncResult, key: &str, values: Vec<Value>) -> Result<Value, CliError> {
    if result.calendars.is_empty() && !result.errors.is_empty() {
        return Err(CliError::new("PROVIDER_UNAVAILABLE", "No calendar data was returned"));
    }
    let mut providers: Vec<_> = result.errors.iter().map(|error| error.provider.as_str()).collect();
    providers.sort_unstable();
    providers.dedup();
    let mut reply = json!({
        "complete": providers.is_empty(),
        "unavailableProviders": providers,
        "from": result.range_start,
        "to": result.range_end,
        "queriedAt": result.synced_at,
    });
    reply[key] = json!(values);
    Ok(reply)
}

async fn create(app: &AppHandle, state: &AppState, new: NewEvent) -> Result<Value, CliError> {
    let input = EventInput {
        calendar_id: new.calendar_id,
        title: new.title,
        start: new.start,
        end: new.end,
        all_day: new.all_day,
        location: new.location,
        description: new.description,
        reminders: new.reminders,
    };
    validate_event(&input)?;
    let _guard = state.sync_lock.lock().await;
    let calendar = writable_calendar(state, &input.calendar_id).await?;
    let (_, account, _) = split_calendar_id(&calendar.id).map_err(argument)?;
    let outcome = match calendar.provider {
        Provider::Google => {
            let token = google_access_token(state, &account).await.map_err(auth_error)?;
            google::cli_create(&state.http, &token, &calendar, &input).await?
        }
        Provider::Apple => {
            let creds = apple_creds(state).map_err(auth_error)?;
            apple::cli_create(&state.http, &creds, &calendar, &input).await?
        }
        Provider::Ics => return Err(CliError::new("READ_ONLY_CALENDAR", "This calendar is read-only")),
    };
    Ok(publish(app, state, &calendar, outcome))
}

async fn update(app: &AppHandle, state: &AppState, edit: EditEvent) -> Result<Value, CliError> {
    if edit.event_id.is_empty() || edit.changes.is_empty() {
        return Err(argument("An eventId and at least one change are required"));
    }
    let _guard = state.sync_lock.lock().await;
    let calendar = writable_calendar(state, &edit.calendar_id).await?;
    let (_, account, _) = split_calendar_id(&calendar.id).map_err(argument)?;
    let outcome = match calendar.provider {
        Provider::Google => {
            let token = google_access_token(state, &account).await.map_err(auth_error)?;
            google::cli_update(&state.http, &token, &calendar, &edit.event_id, &edit.changes).await?
        }
        Provider::Apple => {
            let creds = apple_creds(state).map_err(auth_error)?;
            apple::cli_update(&state.http, &creds, &calendar, &edit.event_id, &edit.changes).await?
        }
        Provider::Ics => return Err(CliError::new("READ_ONLY_CALENDAR", "This calendar is read-only")),
    };
    Ok(publish(app, state, &calendar, outcome))
}

fn auth_error(_: String) -> CliError {
    CliError::new("AUTH_UNAVAILABLE", "DeskCal could not authorize the calendar request")
}

fn publish(app: &AppHandle, state: &AppState, calendar: &CalendarInfo, write: ConfirmedWrite) -> Value {
    let mut event = write.event;
    let settings = state.settings();
    let preferences = settings.calendars.get(&calendar.id);
    let visible = preferences.is_none_or(|prefs| prefs.visible);
    let keep_in_cache = preferences.is_none_or(|prefs| prefs.visible || prefs.notify);
    let mut desktop_status = if visible { "pending" } else { "calendar_hidden" };
    if let Some(event) = &mut event {
        sync::normalize_event(event);
        let mut cache = state.cache.lock().unwrap().clone();
        cache.events.retain(|old| old.calendar_id != event.calendar_id || old.remote_id != event.remote_id);
        let (from, to) = (parse_date(&cache.range_start), parse_date(&cache.range_end));
        if keep_in_cache && matches!((from, to), (Ok(start), Ok(end)) if overlaps(event, start, end)) {
            if !cache.calendars.iter().any(|item| item.id == calendar.id) {
                cache.calendars.push(calendar.clone());
            }
            cache.events.push(event.clone());
        }
        state.set_cache(cache);

        if visible && app.emit_to("main", "event-written", json!({ "event": event, "calendar": calendar })).is_ok() {
            desktop_status = "notified";
        }
    }
    if desktop_status == "pending" {
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            let (start, end) = *app.state::<AppState>().last_range.lock().unwrap();
            sync::sync_range(&app, start, end).await;
        });
    }
    json!({
        "writeStatus": "confirmed",
        "desktopStatus": desktop_status,
        "calendarId": calendar.id,
        "eventId": write.event_id,
        "event": event.as_ref().map(event_json),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exclusive_end_does_not_match_the_next_day() {
        let event: CalEvent = serde_json::from_value(json!({
            "id": "event-1", "calendarId": "cal", "remoteId": "event",
            "title": "test", "start": "2026-12-27", "end": "2026-12-28", "allDay": true
        })).unwrap();
        let start = parse_date("2026-12-28").unwrap();
        let end = start.succ_opt().unwrap();
        assert!(!overlaps(&event, start, end));
    }
}
