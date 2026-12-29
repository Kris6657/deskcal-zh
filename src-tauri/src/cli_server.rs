//! One request per connection on a local per-user Windows named pipe.
use std::{io, time::Duration};
use tauri::AppHandle;
use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
use windows::{
    core::PCWSTR,
    Win32::{
        Foundation::{HLOCAL, LocalFree},
        Security::{Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW,
            PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES},
    },
};

use crate::cli_protocol::{self, CliError, Reply, Request, MAX_REQUEST, MAX_RESPONSE, VERSION};

fn create_pipe(name: &str, sid: &str, first: bool) -> io::Result<NamedPipeServer> {
    // The ACL allows only the desktop's own Windows user. The kernel copies the descriptor
    // as part of CreateNamedPipe, so the call does not borrow the temporary descriptor.
    let sddl: Vec<u16> = format!("D:P(A;;GA;;;{sid})").encode_utf16().chain([0]).collect();
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(PCWSTR(sddl.as_ptr()), 1, &mut descriptor, None)
            .map_err(io::Error::other)?;
        let mut attributes = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: Default::default(),
        };
        let result = ServerOptions::new().first_pipe_instance(first).reject_remote_clients(true)
            .create_with_security_attributes_raw(name, (&mut attributes as *mut SECURITY_ATTRIBUTES).cast());
        LocalFree(Some(HLOCAL(descriptor.0)));
        result
    }
}

pub fn start(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        if let Err(error) = listen(app).await {
            log::error!("DeskCal CLI server failed: {error}");
        }
    });
}

async fn listen(app: AppHandle) -> io::Result<()> {
    let sid = cli_protocol::user_sid().map_err(io::Error::other)?;
    let name = cli_protocol::pipe_name(&sid);
    let mut server = create_pipe(&name, &sid, true)?;
    let permits = std::sync::Arc::new(tokio::sync::Semaphore::new(16));
    loop {
        let permit = permits.clone().acquire_owned().await.map_err(io::Error::other)?;
        server.connect().await?;
        let connected = std::mem::replace(&mut server, create_pipe(&name, &sid, false)?);
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            let _permit = permit;
            serve_connection(app, connected).await;
        });
    }
}

async fn serve_connection(app: AppHandle, mut stream: NamedPipeServer) {
    let request = tokio::time::timeout(
        Duration::from_secs(5), cli_protocol::read_frame::<_, Request>(&mut stream, MAX_REQUEST),
    ).await;
    let result = match request {
        Ok(Ok(request)) if request.version == VERSION => crate::cli_calendar::dispatch(&app, request.command).await,
        Ok(Ok(_)) => Err(CliError::new("VERSION_MISMATCH", "Use the CLI built with this DeskCal version")),
        _ => Err(CliError::new("INVALID_ARGUMENT", "Invalid or incomplete CLI request")),
    };
    let reply = Reply::from(result);
    let write = async {
        if let Err(error) = cli_protocol::write_frame(&mut stream, &reply, MAX_RESPONSE).await {
            if error.kind() == io::ErrorKind::InvalidInput {
                let reply = Reply::from(Err(CliError::new("RESULT_TOO_LARGE", "Query a shorter range or one calendar")));
                let _ = cli_protocol::write_frame(&mut stream, &reply, MAX_RESPONSE).await;
            }
        }
    };
    let _ = tokio::time::timeout(Duration::from_secs(10), write).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn windows_user_pipe_sends_a_response() {
        let sid = cli_protocol::user_sid().unwrap();
        let name = format!("{}.test.{}", cli_protocol::pipe_name(&sid), std::process::id());
        let mut server = create_pipe(&name, &sid, true).unwrap();
        let mut client = tokio::net::windows::named_pipe::ClientOptions::new().open(&name).unwrap();
        server.connect().await.unwrap();
        let reply = Reply::from(Ok(serde_json::json!({"desktopStatus": "notified"})));
        cli_protocol::write_frame(&mut server, &reply, MAX_RESPONSE).await.unwrap();
        let received: Reply = cli_protocol::read_frame(&mut client, MAX_RESPONSE).await.unwrap();
        assert!(received.ok);
    }
}
