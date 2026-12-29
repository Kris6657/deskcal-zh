#![cfg_attr(not(windows), allow(dead_code, unused_imports))]
#[path = "../cli_protocol.rs"]
mod cli_protocol;

use cli_protocol::{CliError, Command, Reply, Request, MAX_REQUEST, MAX_RESPONSE, VERSION};
use std::fmt::Write as _;
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;

const HELP: &str = "\
DeskCal CLI v1

Usage:
  deskcal-cli calendars list
  deskcal-cli events list --from YYYY-MM-DD --to YYYY-MM-DD [--calendar ID]
  deskcal-cli events create --input FILE
  deskcal-cli events update --input FILE
  deskcal-cli --help
  deskcal-cli --version

`--input -` reads UTF-8 JSON from stdin. `--to` is exclusive.
The DeskCal desktop application must be running under the same Windows account.
Commands emit a single JSON object. Exit codes: 0 success, 1 operation failed,
2 invalid arguments, 3 desktop unavailable, 4 write status unknown.
";

fn usage_error(message: impl Into<String>) -> CliError {
    CliError::new("INVALID_ARGUMENT", message)
}

fn file_input<T: serde::de::DeserializeOwned>(path: &str) -> Result<T, CliError> {
    let source: Box<dyn Read> = if path == "-" {
        Box::new(io::stdin().lock())
    } else {
        Box::new(std::fs::File::open(PathBuf::from(path))
            .map_err(|e| usage_error(format!("Cannot open input file: {e}")))?)
    };
    let mut bytes = Vec::new();
    source.take((MAX_REQUEST + 1) as u64).read_to_end(&mut bytes)
        .map_err(|e| usage_error(format!("Cannot read input: {e}")))?;
    if bytes.len() > MAX_REQUEST {
        return Err(usage_error("Input is too large"));
    }
    let data = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes);
    serde_json::from_slice(data).map_err(|e| usage_error(format!("Invalid input JSON: {e}")))
}

fn parse(args: &[String]) -> Result<Command, CliError> {
    let mut words = args.iter().map(String::as_str);
    match (words.next(), words.next()) {
        (Some("calendars"), Some("list")) if words.next().is_none() =>
            Ok(Command::CalendarsList),
        (Some("events"), Some("list")) => {
            let mut from = None;
            let mut to = None;
            let mut calendar_id = None;
            while let Some(flag) = words.next() {
                let target = match flag {
                    "--from" => &mut from,
                    "--to" => &mut to,
                    "--calendar" => &mut calendar_id,
                    _ => return Err(usage_error(format!("Unknown option {flag}"))),
                };
                let value = words.next().filter(|value| !value.is_empty() && !value.starts_with("--"))
                    .ok_or_else(|| usage_error(format!("Missing value for {flag}")))?;
                if target.replace(value.to_owned()).is_some() {
                    return Err(usage_error(format!("Duplicate option {flag}")));
                }
            }
            Ok(Command::EventsList {
                from: from.ok_or_else(|| usage_error("--from is required"))?,
                to: to.ok_or_else(|| usage_error("--to is required"))?,
                calendar_id,
            })
        }
        (Some("events"), Some(operation @ ("create" | "update"))) => {
            let path = match (words.next(), words.next(), words.next()) {
                (Some("--input"), Some(path), None) => path,
                _ => return Err(usage_error("Specify --input FILE or --input -")),
            };
            if operation == "create" {
                Ok(Command::EventsCreate { input: file_input(path)? })
            } else {
                Ok(Command::EventsUpdate { input: file_input(path)? })
            }
        }
        _ => Err(usage_error("Unknown command. Run deskcal-cli --help.")),
    }
}

#[cfg(windows)]
async fn run(command: Command) -> Result<Reply, CliError> {
    use std::time::Duration;
    use tokio::net::windows::named_pipe::ClientOptions;

    let sid = cli_protocol::user_sid()
        .map_err(|_| CliError::new("DESKTOP_UNAVAILABLE", "Cannot identify the Windows user"))?;
    let name = cli_protocol::pipe_name(&sid);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    let mut stream = loop {
        // SECURITY_IDENTIFICATION lets the server identify the client without impersonating it.
        match ClientOptions::new().security_qos_flags(0x0001_0000).open(&name) {
            Ok(stream) => break stream,
            Err(e) if e.raw_os_error() == Some(231) && tokio::time::Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(40)).await;
            }
            Err(_) => return Err(CliError::new("DESKTOP_UNAVAILABLE", "Start the DeskCal desktop build with CLI support")),
        }
    };
    let writes = matches!(command, Command::EventsCreate { .. } | Command::EventsUpdate { .. });
    let request = Request { version: VERSION, command };
    if serde_json::to_vec(&request).map_err(|_| usage_error("Cannot encode request"))?.len() > MAX_REQUEST {
        return Err(usage_error("Request is too large"));
    }
    let exchange = async {
        cli_protocol::write_frame(&mut stream, &request, MAX_REQUEST).await?;
        cli_protocol::read_frame::<_, Reply>(&mut stream, MAX_RESPONSE).await
    };
    let reply = match tokio::time::timeout(Duration::from_secs(180), exchange).await {
        Ok(Ok(reply)) if reply.version == VERSION => reply,
        _ if writes => return Err(CliError::new("WRITE_STATUS_UNKNOWN", "Query the calendar before retrying the write")),
        _ => return Err(CliError::new("DESKTOP_UNAVAILABLE", "The desktop did not return a compatible response")),
    };
    Ok(reply)
}

/// Keep stdout JSON compatible with Windows shells that decode native output
/// using a local code page. JSON parsers recover the original Unicode text.
fn ascii_json(reply: &Reply) -> Result<String, serde_json::Error> {
    let json = serde_json::to_string(reply)?;
    if json.is_ascii() {
        return Ok(json);
    }
    let mut output = String::with_capacity(json.len());
    for ch in json.chars() {
        if ch.is_ascii() {
            output.push(ch);
        } else {
            let mut units = [0; 2];
            for unit in ch.encode_utf16(&mut units) {
                write!(output, "\\u{unit:04x}").expect("writing to String cannot fail");
            }
        }
    }
    Ok(output)
}

#[cfg(test)]
#[test]
fn json_output_round_trips_unicode_in_legacy_shells() {
    let title = "日程 📅";
    let reply = Reply::from(Ok(serde_json::json!({ "title": title })));
    let output = ascii_json(&reply).unwrap();
    assert!(output.is_ascii());
    let decoded: Reply = serde_json::from_str(&output).unwrap();
    assert_eq!(decoded.result.unwrap()["title"], title);
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let args = std::env::args_os().skip(1).map(|arg| arg.into_string())
        .collect::<Result<Vec<_>, _>>();
    if let Ok(args) = &args {
        if args == &["--help"] || args == &["-h"] {
            print!("{HELP}");
            return ExitCode::SUCCESS;
        }
        if args == &["--version"] {
            println!("deskcal-cli {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
    }
    let reply = match args.map_err(|_| usage_error("Arguments must be valid Unicode")).and_then(|args| parse(&args)) {
        #[cfg(windows)]
        Ok(command) => match run(command).await {
            Ok(reply) => reply,
            Err(error) => Reply::from(Err(error)),
        },
        #[cfg(not(windows))]
        Ok(_) => Reply::from(Err(CliError::new("DESKTOP_UNAVAILABLE", "DeskCal CLI requires Windows"))),
        Err(error) => Reply::from(Err(error)),
    };
    let code = match reply.error.as_ref().map(|error| error.code.as_str()) {
        None => 0,
        Some("INVALID_ARGUMENT") => 2,
        Some("DESKTOP_UNAVAILABLE") => 3,
        Some("WRITE_STATUS_UNKNOWN") => 4,
        Some(_) => 1,
    };
    let mut stdout = io::stdout().lock();
    let Ok(json) = ascii_json(&reply) else { return ExitCode::FAILURE };
    if writeln!(stdout, "{json}").is_err() {
        return ExitCode::FAILURE;
    }
    ExitCode::from(code)
}
