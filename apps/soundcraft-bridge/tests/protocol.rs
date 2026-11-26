//! The protocol over stdio, run as the real binary.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::{Proc, peak, sine_wav, tmpdir};
use serde_json::json;

#[test]
fn a_session_is_built_mixed_and_bounced_over_stdio() {
    let dir = tmpdir("bounce");
    let tone = dir.join("Tone.wav");
    sine_wav(&tone, 0.5, 1.0);
    let mut b = Proc::spawn(&["--no-audio"]);

    let s = b.ok("session.new", json!({"name": "Bridge", "sample_rate": 48000}));
    assert_eq!(s["sample_rate"], 48000, "{s}");
    b.ok("file.import_audio", json!({"path": tone.to_str().unwrap()}));
    let doc = b.ok("session.inspect", json!({"detail": "summary"}));
    let track = doc["tracks"][0]["id"].clone();
    assert!(track.is_number(), "{doc}");

    let bounce = |b: &mut Proc, name: &str| {
        let out = dir.join(name);
        b.ok("file.bounce_mix", json!({"path": out.to_str().unwrap(), "start": 0, "end": 48000, "bit_depth": "32f", "dither": false}));
        peak(&out)
    };
    let unity = bounce(&mut b, "unity.wav");
    assert!(unity > 0.1, "the bounce carries the tone: peak {unity}");
    b.ok("mix.volume", json!({"track": track, "db": -6.0}));
    let down = bounce(&mut b, "down.wav");
    let db = 20.0 * (down / unity).log10();
    assert!((db + 6.0).abs() < 0.02, "mix.volume -6 dB moved the bounce by {db:.3} dB");

    // Errors carry a code and a message, and the process lives on.
    let bad = b.request("mix.volume", json!({"track": "Nope", "db": -6}));
    assert_eq!(bad["error"]["code"], "bad_args", "{bad}");
    assert!(bad["error"]["message"].as_str().unwrap().contains("Nope"), "{bad}");
    assert_eq!(b.request("ui.click", json!({}))["error"]["code"], "unsupported");
    assert_eq!(b.request("no.such.command", json!({}))["error"]["code"], "unknown_command");

    let (status, stderr) = b.finish();
    assert!(status.success(), "closing stdin ends the bridge cleanly: {status:?} {stderr}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn bridge_quit_ends_the_process_after_its_reply() {
    let mut b = Proc::spawn(&["--no-audio"]);
    assert_eq!(b.ok("bridge.quit", json!({})), json!({}));
    let status = b.child.wait().unwrap();
    assert!(status.success());
}

#[test]
fn bad_arguments_exit_with_2() {
    let out = common::bin().arg("--bogus").output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("--bogus"));
}

#[test]
fn the_control_port_speaks_the_same_protocol() {
    let b = Proc::spawn(&["--no-audio", "--control", "0"]);
    let mut c = common::Tcp::open(b.port());
    let r = c.request("track.new", json!({"count": 2, "format": "stereo"}));
    assert_eq!(r["id"], "t", "{r}");
    assert_eq!(r["value"]["tracks"].as_array().map(Vec::len), Some(2), "{r}");
    let (status, stderr) = b.finish();
    assert!(status.success(), "{stderr}");
}

#[test]
fn stdin_lines_that_are_not_requests_are_answered_and_not_fatal() {
    let mut b = Proc::spawn(&["--no-audio"]);

    b.send_raw(b"\xff\xfe not utf-8\n");
    let r = b.read_reply();
    assert_eq!((r["id"].is_null(), r["error"]["code"].as_str()), (true, Some("wire")), "{r}");
    assert!(r["error"]["message"].as_str().unwrap().contains("UTF-8"), "{r}");

    b.send_raw(&common::oversized_line());
    let r = b.read_reply();
    assert!(r["error"]["message"].as_str().unwrap().contains("longer than"), "{r}");

    b.send_raw(b"{not json\n");
    assert!(b.read_reply()["error"]["message"].as_str().unwrap().starts_with("bad JSON"));
    b.send_raw(b"{\"id\": 9}\n");
    assert!(b.read_reply()["error"]["message"].as_str().unwrap().contains("`name` required"));

    // The process is alive and in step with the stream: the next request gets its own reply.
    assert_eq!(b.ok("transport.status", json!({}))["playing"], false);
    let (status, stderr) = b.finish();
    assert!(status.success(), "{status:?} {stderr}");
}
