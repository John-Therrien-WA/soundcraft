//! `soundcraft-bridge`: Wild Animal's headless SoundCraft backend. It runs upstream's engine
//! without a window and answers the app kit's line protocol (newline-delimited JSON calls of
//! named commands) over stdio, and over TCP with `--control <port>`. See `README.md` for the
//! command table and the wire.
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

pub mod audio;
mod bridge;
pub mod logger;
pub mod serve;
pub mod wire;

pub use bridge::Bridge;
