//! The control port, run as the real binary: concurrent clients, lines the protocol must refuse
//! without dropping the connection, `bridge.quit`, and the connection cap.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::{Proc, Tcp, oversized_line};
use serde_json::json;

fn spawn() -> (Proc, u16) {
    let b = Proc::spawn(&["--no-audio", "--control", "0"]);
    let port = b.port();
    (b, port)
}

#[test]
fn two_clients_are_served_at_once() {
    let (b, port) = spawn();
    let workers: Vec<_> = (0..2)
        .map(|n| {
            std::thread::spawn(move || {
                let mut c = Tcp::open(port);
                for i in 0..50 {
                    let r = c.request("transport.status", json!({}));
                    assert!(r["value"].is_object(), "client {n} request {i}: {r}");
                }
            })
        })
        .collect();
    // A third client and the stdio channel are served meanwhile.
    let mut c = Tcp::open(port);
    assert!(c.request("session.inspect", json!({}))["value"].is_object());
    for w in workers {
        w.join().unwrap();
    }
    let (status, stderr) = b.finish();
    assert!(status.success(), "{stderr}");
}

#[test]
fn lines_that_are_not_requests_are_answered_and_the_connection_goes_on() {
    let (b, port) = spawn();
    let mut c = Tcp::open(port);

    c.send_raw(b"{not json\n");
    let r = c.reply();
    assert_eq!((r["id"].is_null(), r["error"]["code"].as_str()), (true, Some("wire")), "{r}");
    assert!(r["error"]["message"].as_str().unwrap().starts_with("bad JSON"), "{r}");

    c.send_raw(b"{\"id\": 5}\n");
    let r = c.reply();
    assert_eq!((r["id"].as_i64(), r["error"]["code"].as_str()), (Some(5), Some("wire")), "{r}");
    assert!(r["error"]["message"].as_str().unwrap().contains("`name` required"), "{r}");

    c.send_raw(b"\xff\xfe not utf-8\n");
    let r = c.reply();
    assert!(r["error"]["message"].as_str().unwrap().contains("UTF-8"), "{r}");

    c.send_raw(&oversized_line());
    let r = c.reply();
    assert!(r["error"]["message"].as_str().unwrap().contains("longer than"), "{r}");

    // The reader found its way to the next line: the connection still answers.
    assert!(c.request("transport.status", json!({}))["value"].is_object());
    // And the bridge as a whole is still up for other clients.
    assert!(Tcp::open(port).request("transport.status", json!({}))["value"].is_object());
    let (status, stderr) = b.finish();
    assert!(status.success(), "{stderr}");
}

#[test]
fn bridge_quit_over_tcp_replies_and_ends_the_bridge() {
    let (mut b, port) = spawn();
    let mut c = Tcp::open(port);
    let r = c.request("bridge.quit", json!({}));
    assert_eq!(r["value"], json!({}), "{r}");
    let status = b.child.wait().unwrap();
    assert!(status.success(), "{status:?}");
}

#[test]
fn connections_beyond_the_cap_are_told_so() {
    let (b, port) = spawn();
    let mut held: Vec<Tcp> = (0..16).map(|_| Tcp::open(port)).collect();
    for c in &mut held {
        assert!(c.request("transport.status", json!({}))["value"].is_object());
    }
    let mut extra = Tcp::connect(port);
    let r = extra.reply();
    assert_eq!(r["error"]["code"], "busy", "{r}");
    assert!(r["error"]["message"].as_str().unwrap().contains("too many"), "{r}");
    assert!(extra.try_reply().is_none(), "the extra connection is closed");
    drop(held);
    let (status, stderr) = b.finish();
    assert!(status.success(), "{stderr}");
}
