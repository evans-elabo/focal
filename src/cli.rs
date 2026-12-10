//! The `focal` command line (ADR-016): sends one command to the running
//! Focal over its socket (a named pipe on Windows) and prints the answer.
//! See `focal help`.

use std::io::{BufRead, BufReader, Write};
use std::time::Duration;

use focal_core::remote::{self, HELP};
use serde_json::{Value, json};

/// How long to wait for Focal to answer.
const TIMEOUT: Duration = Duration::from_secs(5);

/// Run the command in `args`; returns the exit code.
pub fn run(args: &[String]) -> i32 {
    match args.first().map(String::as_str) {
        Some("help" | "--help" | "-h") => {
            print!("{HELP}");
            return 0;
        }
        // Also here, not only in main.rs: on Windows `focal` in a terminal
        // is focal.com, this program on its own.
        Some("--version") => {
            println!("focal {}", env!("CARGO_PKG_VERSION"));
            return 0;
        }
        Some("get") => return get(&args[1..]),
        _ => {}
    }
    // `focal blur 40`, `focal blur/40` and `focal focal://blur/40` all work.
    let command = args.join("/");
    // A command this copy doesn't know may be one a newer Focal knows (the
    // command line on the PATH can be older than the Focal running), so
    // it is still sent, and Focal has the last word.
    let (quiet_ok, unknown) = match remote::parse(&command) {
        Ok(request) => (request != remote::Request::Status, None),
        Err(e) => (true, Some(e)),
    };
    match send(&command) {
        Ok(status) => {
            if !quiet_ok {
                println!("{}", serde_json::to_string_pretty(&status).unwrap_or_default());
            }
            0
        }
        Err(e) => match unknown {
            // Focal isn't running (or couldn't be asked): say what's wrong
            // with the command, as before.
            Some(unknown) if e == not_running() => fail(&unknown, 2),
            Some(_) => fail(&e, 2),
            None => fail(&e, 1),
        },
    }
}

/// `focal get effect.blur`: one value from the status, unquoted if text.
fn get(keys: &[String]) -> i32 {
    let [key] = keys else {
        return fail("usage: focal get <key>, e.g. focal get effect.blur", 2);
    };
    let status = match send("status") {
        Ok(s) => s,
        Err(e) => return fail(&e, 1),
    };
    let pointer = format!("/{}", key.replace('.', "/"));
    match status.pointer(&pointer) {
        Some(Value::String(s)) => println!("{s}"),
        Some(v) => println!("{v}"),
        None => return fail(&format!("no \"{key}\" in the status; see focal status"), 2),
    }
    0
}

/// Whether a Focal is running to take commands.
#[allow(dead_code)] // Used only on Windows and Linux.
pub fn is_running() -> bool {
    connect().is_ok()
}

#[cfg(unix)]
fn connect() -> Result<std::os::unix::net::UnixStream, String> {
    let stream = std::os::unix::net::UnixStream::connect(remote::socket_path()).map_err(|_| not_running())?;
    stream.set_read_timeout(Some(TIMEOUT)).map_err(|e| e.to_string())?;
    Ok(stream)
}

/// Focal answers one client at a time; the pipe is busy meanwhile.
#[cfg(windows)]
fn connect() -> Result<std::fs::File, String> {
    const ERROR_PIPE_BUSY: i32 = 231;
    let started = std::time::Instant::now();
    loop {
        match std::fs::OpenOptions::new().read(true).write(true).open(remote::pipe_name()) {
            Ok(pipe) => return Ok(pipe),
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) && started.elapsed() < TIMEOUT => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(_) => return Err(not_running()),
        }
    }
}

fn not_running() -> String {
    format!("Focal is not running; start it with: {}", focal_core::platform::START_HINT)
}

/// Send `command` and return the state Focal reports afterwards.
fn send(command: &str) -> Result<Value, String> {
    let stream = connect()?;
    let mut out = &stream;
    writeln!(out, "{}", json!({ "command": command })).map_err(|e| format!("could not send the command: {e}"))?;
    let mut line = String::new();
    BufReader::new(&stream).read_line(&mut line).map_err(|e| format!("no answer from Focal: {e}"))?;
    let reply: Value = serde_json::from_str(&line).map_err(|_| "Focal sent an answer this version cannot read".to_string())?;
    if reply["ok"] == Value::Bool(true) {
        Ok(reply["status"].clone())
    } else {
        Err(reply["error"].as_str().unwrap_or("Focal could not do that").to_string())
    }
}

fn fail(message: &str, code: i32) -> i32 {
    eprintln!("focal: {message}");
    code
}
