//! Versioned, length-prefixed UTF-8 JSON shared by the desktop and its CLI.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const VERSION: u32 = 1;
pub const MAX_REQUEST: usize = 128 * 1024;
pub const MAX_RESPONSE: usize = 8 * 1024 * 1024;

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Request {
    pub version: u32,
    pub command: Command,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "name", rename_all = "snake_case", rename_all_fields = "camelCase", deny_unknown_fields)]
pub enum Command {
    CalendarsList,
    EventsList { from: String, to: String, calendar_id: Option<String> },
    EventsCreate { input: NewEvent },
    EventsUpdate { input: EditEvent },
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NewEvent {
    pub calendar_id: String,
    pub title: String,
    pub start: String,
    pub end: String,
    #[serde(default)]
    pub all_day: bool,
    pub location: Option<String>,
    pub description: Option<String>,
    #[serde(default)]
    pub reminders: Vec<i64>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EditEvent {
    pub calendar_id: String,
    pub event_id: String,
    pub changes: Changes,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Changes {
    pub title: Option<String>,
    pub start: Option<String>,
    pub end: Option<String>,
    pub all_day: Option<bool>,
    pub location: Option<String>,
    pub description: Option<String>,
    pub reminders: Option<Vec<i64>>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CliError {
    pub code: String,
    pub message: String,
}

impl CliError {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self { code: code.into(), message: message.into() }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Reply {
    pub version: u32,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<CliError>,
}

impl From<Result<Value, CliError>> for Reply {
    fn from(result: Result<Value, CliError>) -> Self {
        match result {
            Ok(result) => Self { version: VERSION, ok: true, result: Some(result), error: None },
            Err(error) => Self { version: VERSION, ok: false, result: None, error: Some(error) },
        }
    }
}

pub async fn read_frame<R, T>(stream: &mut R, max: usize) -> io::Result<T>
where
    R: AsyncRead + Unpin,
    T: serde::de::DeserializeOwned,
{
    let len = stream.read_u32_le().await? as usize;
    if len == 0 || len > max {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "Invalid frame size"));
    }
    let mut data = vec![0; len];
    stream.read_exact(&mut data).await?;
    serde_json::from_slice(&data).map_err(io::Error::other)
}

pub async fn write_frame<W, T>(stream: &mut W, value: &T, max: usize) -> io::Result<()>
where
    W: AsyncWrite + Unpin,
    T: Serialize,
{
    let data = serde_json::to_vec(value).map_err(io::Error::other)?;
    if data.len() > max {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "Frame exceeds size limit"));
    }
    stream.write_u32_le(data.len() as u32).await?;
    stream.write_all(&data).await?;
    stream.flush().await
}

/// Obtain the token's user SID directly, independent of shell environment variables.
#[cfg(windows)]
pub fn user_sid() -> windows::core::Result<String> {
    use std::mem::{size_of, MaybeUninit};
    use windows::{
        core::PWSTR,
        Win32::{
            Foundation::{CloseHandle, HANDLE, HLOCAL, LocalFree},
            Security::{Authorization::ConvertSidToStringSidW, GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER},
            System::Threading::{GetCurrentProcess, OpenProcessToken},
        },
    };
    struct Token(HANDLE);
    impl Drop for Token {
        fn drop(&mut self) { unsafe { let _ = CloseHandle(self.0); } }
    }

    // Win32 supplies the buffer length and writes a TOKEN_USER with an embedded SID.
    unsafe {
        let mut raw_token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw_token)?;
        let token = Token(raw_token);
        let mut bytes = 0u32;
        let _ = GetTokenInformation(token.0, TokenUser, None, 0, &mut bytes);
        if bytes < size_of::<TOKEN_USER>() as u32 {
            return Err(windows::core::Error::from_win32());
        }
        let mut aligned = vec![MaybeUninit::<usize>::uninit(); (bytes as usize).div_ceil(size_of::<usize>())];
        GetTokenInformation(token.0, TokenUser, Some(aligned.as_mut_ptr().cast()), bytes, &mut bytes)?;
        let user = &*aligned.as_ptr().cast::<TOKEN_USER>();
        let mut sid = PWSTR::null();
        ConvertSidToStringSidW(user.User.Sid, &mut sid)?;
        let result = sid.to_string();
        LocalFree(Some(HLOCAL(sid.0.cast())));
        result.map_err(Into::into)
    }
}

pub fn pipe_name(sid: &str) -> String {
    format!(r"\\.\pipe\com.nochiski.deskcal.zhcn.cli.v{VERSION}.{sid}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn json_frame_preserves_utf8() {
        let (mut sender, mut receiver) = tokio::io::duplex(1024);
        let value = serde_json::json!({"title": "\u{6d4b}\u{8bd5}"});
        write_frame(&mut sender, &value, MAX_REQUEST).await.unwrap();
        assert_eq!(read_frame::<_, Value>(&mut receiver, MAX_REQUEST).await.unwrap(), value);
    }

    #[tokio::test]
    async fn invalid_frame_lengths_are_rejected_before_reading_payload() {
        let (mut sender, mut receiver) = tokio::io::duplex(64);
        sender.write_u32_le(129).await.unwrap();
        let error = read_frame::<_, Value>(&mut receiver, 128).await.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }
}
