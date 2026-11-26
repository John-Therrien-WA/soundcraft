//! The wire: a line protocol shaped after the app kit's wire version 1, so the bridge can be one
//! more engine behind the same door; where it still differs from the kit's, the crate README's
//! Wire section lists. One JSON object per line both ways:
//!
//! - first, on every connection, `{"event": "ready", "data": {"wire": 1, "door":
//!   "soundcraft-bridge", "pid", "via", "commands": [names]}}`;
//! - a call `{"id", "name", "args"}` (`args` a JSON object, `{}` when left out);
//! - its reply `{"id", "value"}`, or `{"id", "error": {"code", "message"}}` where `code` is a
//!   stable word ([`Code`]); a line that is not a call is answered with `"id": null`.

use crate::Bridge;
use serde_json::{Value, json};
use soundcraft_engine::EngineError;
use std::io::{BufRead, Read};

/// The kit's wire version this door speaks.
pub const WIRE: u32 = 1;

/// Why a call failed, as a stable word a caller can branch on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Code {
    /// The line is not a call: not JSON, not UTF-8, too long, no `name`, `args` not an object.
    Wire,
    /// Too many control connections are open.
    Busy,
    UnknownCommand,
    /// The command's arguments are wrong.
    BadArgs,
    /// The command cannot run in the session's present state (no tracks, no selection, ...).
    Disabled,
    NotFound,
    Io,
    /// The bridge or the engine does not do this (recording, anything needing a window).
    Unsupported,
    /// The audio output is down and the command needs it.
    OutputDown,
    Internal,
}

impl Code {
    pub fn as_str(self) -> &'static str {
        match self {
            Code::Wire => "wire",
            Code::Busy => "busy",
            Code::UnknownCommand => "unknown_command",
            Code::BadArgs => "bad_args",
            Code::Disabled => "disabled",
            Code::NotFound => "not_found",
            Code::Io => "io",
            Code::Unsupported => "unsupported",
            Code::OutputDown => "output_down",
            Code::Internal => "internal",
        }
    }
}

/// A call that failed: its code and a message for people.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallError {
    pub code: Code,
    pub message: String,
}

impl CallError {
    pub fn new(code: Code, message: impl Into<String>) -> CallError {
        CallError { code, message: message.into() }
    }

    /// The reply line's `error` object.
    pub fn json(&self) -> Value {
        json!({"code": self.code.as_str(), "message": self.message})
    }
}

impl From<EngineError> for CallError {
    fn from(e: EngineError) -> CallError {
        let code = match &e {
            EngineError::UnknownCommand(_) => Code::UnknownCommand,
            EngineError::Disabled(..) => Code::Disabled,
            EngineError::BadParams(..) => Code::BadArgs,
            EngineError::NotFound(_) => Code::NotFound,
            EngineError::Io(_) => Code::Io,
            EngineError::Unsupported(_) => Code::Unsupported,
            EngineError::Internal(..) => Code::Internal,
        };
        CallError::new(code, e.to_string())
    }
}

/// The first line on a connection: the wire version and every command name.
pub fn ready(bridge: &Bridge, via: &str) -> String {
    json!({"event": "ready", "data": {"wire": WIRE, "door": "soundcraft-bridge", "pid": std::process::id(), "via": via, "commands": bridge.command_names()}})
        .to_string()
}

/// Longest accepted request line (bytes, without the newline): the app's bound, room for the
/// largest plugin state `mix.insert_state` carries plus 1 MiB of JSON around it.
pub const MAX_LINE: usize = soundcraft_engine::model::b64::MAX_DECODED_BYTES.div_ceil(3) * 4 + (1 << 20);

/// What one read of a request stream gave.
#[derive(Debug, PartialEq, Eq)]
pub enum Next {
    /// A request line (never empty or blank).
    Line(String),
    /// A line that cannot be a request (too long, or not UTF-8), already skipped to its newline:
    /// the reply to send, and then reading goes on.
    Reject(String),
    /// End of stream.
    Eof,
    /// The stream failed.
    Failed(String),
}

/// The reply to a line that is not a call.
pub fn rejection(code: Code, message: &str) -> String {
    json!({"id": null, "error": CallError::new(code, message).json()}).to_string()
}

/// Read the next request from `reader`: blank lines are skipped, and a line that is too long or
/// not UTF-8 is answered with an error reply rather than ending the stream.
pub fn next_request(reader: &mut impl BufRead, buf: &mut Vec<u8>, max: usize) -> Next {
    loop {
        match read_bounded_line(reader, buf, max) {
            Ok(true) => {}
            Ok(false) => return Next::Eof,
            Err(ReadError::TooLong) => return Next::Reject(rejection(Code::Wire, &format!("request line longer than {max} bytes; it was skipped"))),
            Err(ReadError::Io(e)) => return Next::Failed(e),
        }
        match std::str::from_utf8(buf) {
            Ok(line) if line.trim().is_empty() => {}
            Ok(line) => return Next::Line(line.to_string()),
            Err(_) => return Next::Reject(rejection(Code::Wire, "request line is not UTF-8; it was skipped")),
        }
    }
}

/// Why a line could not be read.
#[derive(Debug, PartialEq, Eq)]
pub enum ReadError {
    /// Longer than the limit; the rest of the line has been discarded.
    TooLong,
    Io(String),
}

/// Read one `\n`-terminated line of at most `max` bytes into `buf` (newline and a trailing `\r`
/// stripped). `Ok(false)` at end of stream. A line over `max` is discarded up to its newline, so
/// the next read starts on the next line, and reported as [`ReadError::TooLong`].
pub fn read_bounded_line(reader: &mut impl BufRead, buf: &mut Vec<u8>, max: usize) -> Result<bool, ReadError> {
    buf.clear();
    let limit = u64::try_from(max).unwrap_or(u64::MAX).saturating_add(1);
    let n = reader.by_ref().take(limit).read_until(b'\n', buf).map_err(|e| ReadError::Io(e.to_string()))?;
    if n == 0 {
        return Ok(false);
    }
    if buf.last() == Some(&b'\n') {
        buf.pop();
        if buf.last() == Some(&b'\r') {
            buf.pop();
        }
        return Ok(true);
    }
    if buf.len() > max {
        buf.clear();
        skip_line(reader).map_err(|e| ReadError::Io(e.to_string()))?;
        return Err(ReadError::TooLong);
    }
    Ok(true)
}

/// Discard input up to and including the next newline (or the end of the stream).
fn skip_line(reader: &mut impl BufRead) -> std::io::Result<()> {
    loop {
        let chunk = reader.fill_buf()?;
        if chunk.is_empty() {
            return Ok(());
        }
        match chunk.iter().position(|&b| b == b'\n') {
            Some(i) => {
                reader.consume(i + 1);
                return Ok(());
            }
            None => {
                let n = chunk.len();
                reader.consume(n);
            }
        }
    }
}

/// Answer one call line with one reply line (no newline).
pub fn answer(bridge: &mut Bridge, line: &str) -> String {
    let msg = match serde_json::from_str::<Value>(line) {
        Ok(m) => m,
        Err(e) => return rejection(Code::Wire, &format!("bad JSON: {e}")),
    };
    let id = msg.get("id").cloned().unwrap_or(Value::Null);
    let outcome = match (msg.get("name").and_then(Value::as_str), msg.get("args")) {
        (None, _) => Err(CallError::new(Code::Wire, "`name` required")),
        (Some(name), None) => bridge.call(name, json!({})),
        (Some(name), Some(args)) if args.is_object() => bridge.call(name, args.clone()),
        (Some(name), Some(_)) => Err(CallError::new(Code::Wire, format!("`{name}`: `args` must be a JSON object"))),
    };
    match outcome {
        Ok(value) => json!({"id": id, "value": value}),
        Err(e) => json!({"id": id, "error": e.json()}),
    }
    .to_string()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn lines_are_read_up_to_the_limit() {
        let mut buf = Vec::new();
        let mut input: &[u8] = b"aaaaaaaaaa\nbb\r\ncc";
        assert_eq!(read_bounded_line(&mut input, &mut buf, 10), Ok(true));
        assert_eq!(buf, b"aaaaaaaaaa");
        assert_eq!(read_bounded_line(&mut input, &mut buf, 10), Ok(true));
        assert_eq!(buf, b"bb");
        assert_eq!(read_bounded_line(&mut input, &mut buf, 10), Ok(true));
        assert_eq!(buf, b"cc");
        assert_eq!(read_bounded_line(&mut input, &mut buf, 10), Ok(false));
        let long = [b'x'; 100];
        let mut input: &[u8] = &long;
        assert_eq!(read_bounded_line(&mut input, &mut buf, 10), Err(ReadError::TooLong));
        assert_eq!(read_bounded_line(&mut input, &mut buf, 10), Ok(false));
    }

    #[test]
    fn a_long_line_is_skipped_and_the_next_one_read() {
        let mut input = Vec::new();
        input.extend_from_slice(&[b'x'; 5000]);
        input.extend_from_slice(b"\nok\n\xff\xfe\n   \nlast\n");
        // A small buffer makes the skip cross several fills.
        let mut r = std::io::BufReader::with_capacity(16, &input[..]);
        let mut buf = Vec::new();
        let rejected = |n: Next| matches!(n, Next::Reject(m) if m.contains("\"code\":\"wire\""));
        assert!(rejected(next_request(&mut r, &mut buf, 100)));
        assert_eq!(next_request(&mut r, &mut buf, 100), Next::Line("ok".into()));
        assert!(rejected(next_request(&mut r, &mut buf, 100)), "not UTF-8");
        assert_eq!(next_request(&mut r, &mut buf, 100), Next::Line("last".into()), "blank lines are skipped");
        assert_eq!(next_request(&mut r, &mut buf, 100), Next::Eof);
    }

    #[test]
    fn replies_carry_the_id_and_the_outcome() {
        let mut b = Bridge::silent(soundcraft_engine::Engine::default());
        let ok: Value = serde_json::from_str(&answer(&mut b, r#"{"id":7,"name":"session.inspect"}"#)).unwrap();
        assert_eq!(ok["id"].as_i64(), Some(7), "{ok}");
        assert!(ok["value"]["tracks"].is_array(), "{ok}");
        let bad: Value = serde_json::from_str(&answer(&mut b, r#"{"id":"x","name":"nope","args":{}}"#)).unwrap();
        assert_eq!((bad["id"].as_str(), bad["error"]["code"].as_str()), (Some("x"), Some("unknown_command")), "{bad}");
        let junk: Value = serde_json::from_str(&answer(&mut b, "{not json")).unwrap();
        assert_eq!((junk["id"].is_null(), junk["error"]["code"].as_str()), (true, Some("wire")), "{junk}");
        let list: Value = serde_json::from_str(&answer(&mut b, r#"{"id":1,"name":"session.inspect","args":[1]}"#)).unwrap();
        assert_eq!(list["error"]["code"], "wire", "{list}");
    }
}
