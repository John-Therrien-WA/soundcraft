//! The bridge: an engine answering calls without a window, and the audio player its transport
//! requests reach. Its command table is the engine's (every command by its own name) and a few of
//! the bridge's own ([`OWN`]); `commands.list` describes them all.
//!
//! The transport glue follows the app's (`crates/ui-egui/src/app/playback.rs`, `handle_transport`,
//! `start_play`, `stop_play`): commands queue [`TransportRequest`]s on the engine, the bridge turns
//! them into [`Player`] calls after each command, and while playing it reads the player's position
//! back into `engine.transport`, so upstream's own `transport.status` command reports it too. The
//! dispatch is the bridge's own: the app's control server needs egui, and `automation::Headless`
//! drops transport requests.

use crate::wire::{CallError, Code};
use serde_json::{Value, json};
use soundcraft_engine::cmd::{command_specs, find_command};
use soundcraft_engine::{Engine, TransportRequest};
use soundcraft_playback::{OutputTrouble, Player, loops};
use soundcraft_time::{Range, Samples};
use std::time::{Duration, Instant};

/// The transport commands that start sound; refused while the output is in trouble.
const PLAY_COMMANDS: [&str; 4] = ["transport.play", "transport.toggle", "transport.play_selection", "transport.half_speed"];
/// How long a play attempt after a stall may sit still before the stall counts as unrecovered.
const PROBE: Duration = Duration::from_millis(1500);

/// The bridge's own commands: name, summary, argument shape, whether it changes the session.
/// `transport.status` stands in for the engine's command of that name.
const OWN: [(&str, &str, &str, bool); 5] = [
    ("commands.list", "List every command: name, summary, argument shape, whether it changes the session", "{}", false),
    (
        "transport.status",
        "The transport as it plays: playing, position, the place on the tempo map every plugin is told, the output device and any trouble",
        "{}",
        false,
    ),
    ("audio.devices", "The output devices with their sample rates and buffer ranges", "{}", false),
    ("engine.parity", "Upstream's parity report", "{}", false),
    ("bridge.quit", "End the bridge after this reply", "{}", false),
];
/// Engine commands the table leaves out: `commands.list` replaces the engine's own listing.
const LEFT_OUT: [&str; 1] = ["engine.commands"];

/// Why the output stopped, and whether playing again is worth one try.
struct Trouble {
    what: String,
    /// A stall may be a device that slept; a lost device or an engine bug does not mend.
    mends: bool,
}

/// An engine, its player, and what the protocol needs around them.
pub struct Bridge {
    pub engine: Engine,
    player: Player,
    /// The engine revision last sent to the player.
    sent_rev: u64,
    /// What stopped the audio output, once it has.
    trouble: Option<Trouble>,
    /// After a stall: when the retry began and where the position stood once it played. The stall clears once the
    /// position moves, and stands again if it does not within [`PROBE`].
    probe: Option<(Instant, Option<Samples>)>,
    /// The loop the player goes round while it plays one (as the player filters it).
    looping: Option<Range>,
    quit: bool,
}

impl Bridge {
    /// A bridge playing through `player` (opened on `engine`'s session).
    pub fn new(engine: Engine, player: Player) -> Bridge {
        let sent_rev = engine.revision;
        Bridge { engine, player, sent_rev, trouble: None, probe: None, looping: None, quit: false }
    }

    /// A bridge on upstream's silent clock: the transport and the mix run in real time and no
    /// audio device is opened (`--no-audio`).
    pub fn silent(engine: Engine) -> Bridge {
        let player = Player::silent(engine.session_arc());
        Bridge::new(engine, player)
    }

    pub fn player(&self) -> &Player {
        &self.player
    }

    /// True once `bridge.quit` was answered.
    pub fn quit_requested(&self) -> bool {
        self.quit
    }

    /// Every command name the bridge answers, the bridge's own first.
    pub fn command_names(&self) -> Vec<&'static str> {
        OWN.iter().map(|c| c.0).chain(self.engine_commands().map(|c| c.id)).collect()
    }

    /// The engine's commands in the table: all but those the bridge answers itself or leaves out.
    fn engine_commands(&self) -> impl Iterator<Item = &'static soundcraft_engine::cmd::CommandSpec> {
        command_specs().iter().filter(|c| !LEFT_OUT.contains(&c.id) && !OWN.iter().any(|o| o.0 == c.id))
    }

    /// `commands.list`: name, summary, argument shape and whether it changes the session (an
    /// engine command that is journalled does), for every command.
    fn commands_list(&self) -> Value {
        let own = OWN.iter().map(|(name, summary, args, mutates)| json!({"name": name, "summary": summary, "args": args, "mutates": mutates}));
        let engine = self.engine_commands().map(|c| json!({"name": c.id, "summary": c.label, "args": c.params, "mutates": c.journal}));
        json!({"commands": own.chain(engine).collect::<Vec<_>>()})
    }

    /// Answer one call: a command of the table by its name, with its arguments.
    pub fn call(&mut self, name: &str, args: Value) -> Result<Value, CallError> {
        self.tick();
        match name {
            "commands.list" => Ok(self.commands_list()),
            "transport.status" => Ok(self.status()),
            "audio.devices" => Ok(crate::audio::devices_json()),
            "engine.parity" => Ok(soundcraft_engine::catalog::parity_json()),
            "bridge.quit" => {
                self.quit = true;
                Ok(json!({}))
            }
            m if m.starts_with("ui.") => Err(CallError::new(Code::Unsupported, format!("`{m}` needs the desktop app; the bridge has no window"))),
            m if !LEFT_OUT.contains(&m) && find_command(m).is_some() => self.execute(m, &args),
            other => Err(CallError::new(Code::UnknownCommand, format!("unknown command `{other}`; `commands.list` lists them"))),
        }
    }

    /// The transport and the output device: position in session samples, read from the player,
    /// and the place on the tempo map as every plugin is told it (`soundcraft_mix::transport_at`,
    /// the struct the mixer hands the plugins, so the two never disagree).
    pub fn status(&mut self) -> Value {
        self.tick();
        let t = self.engine.transport;
        let s = self.engine.session();
        let rate = s.sample_rate.hz();
        let looping = self.looping.filter(|_| t.playing);
        let m = soundcraft_mix::transport_at(s, t.position, t.playing, t.recording, looping);
        let p = &self.player;
        json!({
            "playing": t.playing,
            "recording": t.recording,
            "position": t.position,
            "seconds": m.seconds,
            "sample_rate": rate,
            "speed": p.speed(),
            "musical": {
                "tempo": m.tempo,
                "numerator": m.numerator,
                "denominator": m.denominator,
                "quarters": m.quarters,
                "bar": m.bar,
                "bar_start": m.bar_start,
                "loop": m.cycle.map(|c| json!({
                    "start": c.start_samples,
                    "end": c.end_samples,
                    "start_seconds": c.start_seconds,
                    "end_seconds": c.end_seconds,
                    "start_quarters": c.start_quarters,
                    "end_quarters": c.end_quarters,
                })),
            },
            "device": {
                "name": p.device_name,
                "sample_rate": p.device_rate,
                "buffer": p.device_buffer,
                "channels": p.device_channels,
                "silent": p.silent,
                "resampling": !p.silent && p.device_rate != rate,
            },
            "trouble": self.trouble.as_ref().map(|t| &t.what),
        })
    }

    /// Follow the player: read the position back while playing, stop when playback ended or the
    /// output failed, hand a changed session to the audio thread, and drop retired plugins.
    pub fn tick(&mut self) {
        self.watch_output();
        if self.engine.transport.playing {
            let still = self.player.is_playing();
            self.engine.transport.position = self.player.position();
            if !still {
                self.stop_play();
            }
        }
        self.watch_probe();
        self.send_session();
        // Retired plugin instances and session snapshots are dropped here, off the audio thread.
        // The bridge opens no plugin editors, so there are no editor edits to apply.
        let _ = self.player.idle();
    }

    fn execute(&mut self, id: &str, params: &Value) -> Result<Value, CallError> {
        if PLAY_COMMANDS.contains(&id)
            && let Some(t) = &self.trouble
        {
            if !t.mends {
                return Err(CallError::new(Code::OutputDown, format!("`{id}`: the audio output is down ({}); restart the bridge", t.what)));
            }
            if self.probe.is_none() {
                self.probe = Some((Instant::now(), None));
            }
        }
        let r = self.engine.execute(id, params).map_err(CallError::from);
        let refused = self.handle_transport();
        self.send_session();
        match (r, refused) {
            (Ok(_), Some(e)) => Err(e),
            (r, _) => r,
        }
    }

    fn send_session(&mut self) {
        if self.engine.revision != self.sent_rev {
            self.sent_rev = self.engine.revision;
            self.player.update_session(self.engine.session_arc());
        }
    }

    fn watch_output(&mut self) {
        let Some(t) = self.player.trouble() else { return };
        self.note_trouble(t);
    }

    /// Record that the output failed, and stop the transport.
    fn note_trouble(&mut self, t: OutputTrouble) {
        let what = match t {
            OutputTrouble::Bug => "the audio engine hit an internal error".to_string(),
            OutputTrouble::Gone => format!("`{}` was disconnected", self.player.device_name),
            OutputTrouble::Stalled => format!("`{}` stopped asking for audio", self.player.device_name),
        };
        log::error!("audio output: {what}; the transport stopped");
        if self.engine.transport.playing {
            self.stop_play();
        }
        self.probe = None;
        self.trouble = Some(Trouble { what, mends: t == OutputTrouble::Stalled });
    }

    /// A play attempt after a stall: the position moving clears it; sitting still stops it again.
    fn watch_probe(&mut self) {
        let Some((since, from)) = self.probe else { return };
        let pos = self.engine.transport.position;
        if !self.engine.transport.playing {
            if since.elapsed() > PROBE {
                self.probe = None;
            }
            return;
        }
        if from.is_none() {
            self.probe = Some((since, Some(pos)));
        } else if from != Some(pos) {
            self.probe = None;
            self.trouble = None;
        } else if since.elapsed() > PROBE {
            self.probe = None;
            if let Some(t) = &self.trouble {
                log::error!("audio output: {}; still stalled", t.what);
            }
            self.stop_play();
        }
    }

    /// Turn the engine's queued transport requests into player calls. Returns the refusal of a
    /// request the bridge cannot serve.
    fn handle_transport(&mut self) -> Option<CallError> {
        let mut refused = None;
        for r in std::mem::take(&mut self.engine.transport_requests) {
            match r {
                TransportRequest::ResetSession => {
                    let p = &self.player;
                    p.stop();
                    p.set_recording(false);
                    p.set_speed(1.0);
                    p.locate(self.engine.transport.position);
                }
                TransportRequest::Play => {
                    if !self.engine.transport.playing {
                        self.play_from_selection();
                    }
                }
                // As the app has it: play on from `at`, ignoring the selection (its end and loop).
                TransportRequest::PlayFrom(at) => {
                    if self.engine.transport.playing {
                        self.player.play(at, None, None);
                        self.looping = None;
                        self.engine.transport.position = at;
                    } else {
                        self.start_play(at, None, None);
                    }
                }
                TransportRequest::Stop | TransportRequest::Pause => self.stop_play(),
                TransportRequest::TogglePlay => {
                    if self.engine.transport.playing {
                        self.stop_play();
                    } else {
                        self.play_from_selection();
                    }
                }
                TransportRequest::Record => refused = Some(CallError::new(Code::Unsupported, "transport.record: the bridge does not record yet")),
                TransportRequest::Locate(at) => {
                    if self.engine.transport.playing {
                        self.player.locate(at);
                    } else {
                        // As the engine's `locate` does: a selection that does not hold `at`
                        // becomes the point `at`.
                        let s = self.engine.session_mut();
                        s.edit.playhead = at;
                        if s.edit.selection.is_empty() || !s.edit.selection.contains(at) {
                            s.edit.selection = Range::point(at);
                        }
                    }
                    self.engine.transport.position = at;
                }
                TransportRequest::PlaySelection => {
                    let sel = self.engine.session().edit.selection;
                    self.start_play(sel.start, Some(sel.end.max(sel.start + 1)), None);
                }
                TransportRequest::HalfSpeed => {
                    self.player.set_speed(0.5);
                    self.play_from_selection();
                }
                TransportRequest::Scrub(at) => self.engine.transport.position = at,
                TransportRequest::AllNotesOff => {}
            }
        }
        refused
    }

    /// Play from the selection, honouring loop playback, pre and post roll, and the selection end.
    fn play_from_selection(&mut self) {
        let s = self.engine.session();
        let sel = s.edit.selection;
        let preroll = if s.edit.pre_post_roll { s.edit.pre_roll } else { 0 };
        let postroll = if s.edit.pre_post_roll { s.edit.post_roll } else { 0 };
        if s.edit.loop_playback && !sel.is_empty() {
            self.start_play(sel.start, None, Some(sel));
        } else if !sel.is_empty() {
            self.start_play((sel.start - preroll).max(0), Some(sel.end + postroll), None);
        } else {
            self.start_play((sel.start - preroll).max(0), None, None);
        }
    }

    fn start_play(&mut self, from: Samples, end: Option<Samples>, looped: Option<Range>) {
        self.sent_rev = self.engine.revision;
        self.player.update_session(self.engine.session_arc());
        self.player.play(from, end, looped);
        self.looping = looped.filter(|l| loops(*l));
        self.engine.transport.playing = true;
        self.engine.transport.position = from;
    }

    fn stop_play(&mut self) {
        if self.engine.transport.playing {
            self.engine.transport.position = self.player.position();
        }
        // Half speed is a command of its own; Stop must not leave that rate for the next Play.
        self.player.set_speed(1.0);
        self.player.stop();
        self.looping = None;
        self.engine.transport.playing = false;
        self.engine.transport.recording = false;
        if self.engine.session().edit.insertion_follows_playback {
            let pos = self.engine.transport.position;
            self.engine.session_mut().edit.selection = Range::point(pos);
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn bridge() -> Bridge {
        let mut b = Bridge::silent(Engine::default());
        b.call("session.new", json!({"sample_rate": 48000})).unwrap();
        b
    }

    /// Call `transport.status` until `done` holds (or two seconds pass).
    fn wait(b: &mut Bridge, done: impl Fn(&Value) -> bool) -> Value {
        let t0 = Instant::now();
        loop {
            let s = b.status();
            if done(&s) || t0.elapsed() > Duration::from_secs(2) {
                return s;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn play_locate_and_stop_reach_the_silent_clock() {
        let mut b = bridge();
        let s = b.status();
        assert_eq!((s["playing"].as_bool(), s["position"].as_i64()), (Some(false), Some(0)), "{s}");
        assert_eq!(s["device"]["silent"], true);

        b.call("transport.play", json!({})).unwrap();
        let s = wait(&mut b, |s| s["position"].as_i64().unwrap() >= 4_800);
        assert_eq!(s["playing"], true, "{s}");
        assert!(s["position"].as_i64().unwrap() >= 4_800, "the clock moves the position: {s}");

        // Locate while playing jumps the player; the position keeps counting from there.
        b.call("transport.locate", json!({"at": 480_000})).unwrap();
        let s = wait(&mut b, |s| s["position"].as_i64().unwrap() > 480_000);
        assert!((480_000..528_000).contains(&s["position"].as_i64().unwrap()), "{s}");

        b.call("transport.stop", json!({})).unwrap();
        let stopped = b.status();
        assert_eq!(stopped["playing"], false);
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(b.status()["position"], stopped["position"], "a stopped transport stays put");

        // Locate while stopped moves the stopped playhead, and upstream's command agrees.
        b.call("transport.locate", json!({"at": {"seconds": 2.0}})).unwrap();
        assert_eq!(b.status()["position"], 96_000);
        assert_eq!(b.engine.transport.position, 96_000, "upstream's own transport agrees");
    }

    #[test]
    fn play_from_starts_at_from_wherever_the_selection_was() {
        let mut b = bridge();
        b.call("transport.play", json!({"from": 96_000})).unwrap();
        let s = b.status();
        assert!((96_000..120_000).contains(&s["position"].as_i64().unwrap()), "{s}");
        let s = wait(&mut b, |s| s["position"].as_i64().unwrap() > 96_000);
        assert!(s["position"].as_i64().unwrap() >= 96_000, "{s}");
        b.call("transport.stop", json!({})).unwrap();
        // A selection elsewhere does not hold `from` either: `from` wins.
        b.engine.session_mut().edit.selection = Range { start: 10_000, end: 20_000 };
        b.call("transport.play", json!({"from": 48_000})).unwrap();
        let s = b.status();
        assert!((48_000..72_000).contains(&s["position"].as_i64().unwrap()), "{s}");
        b.call("transport.stop", json!({})).unwrap();
        // A selection that holds `from` is kept, and plays to its end.
        b.engine.session_mut().edit.selection = Range { start: 0, end: 9_600 };
        b.call("transport.play", json!({"from": 4_800})).unwrap();
        let s = b.status();
        assert!((4_800..9_600).contains(&s["position"].as_i64().unwrap()), "from inside a selection: {s}");
        let s = wait(&mut b, |s| s["playing"] == false);
        assert!(s["position"].as_i64().unwrap() >= 9_600, "{s}");
    }

    #[test]
    fn a_lost_output_refuses_play_and_says_why() {
        let mut b = bridge();
        b.note_trouble(OutputTrouble::Gone);
        let s = b.status();
        assert!(s["trouble"].as_str().unwrap().contains("disconnected"), "{s}");
        for m in ["transport.play", "transport.toggle", "transport.play_selection", "transport.half_speed"] {
            let e = b.call(m, json!({})).unwrap_err();
            assert_eq!(e.code, Code::OutputDown, "{m}: {e:?}");
            assert!(e.message.contains("disconnected") && e.message.contains("restart"), "{m}: {e:?}");
        }
        assert_eq!(b.status()["playing"], false);
        // Stopping and locating still work.
        b.call("transport.stop", json!({})).unwrap();
        b.call("transport.locate", json!({"at": 480})).unwrap();
        assert_eq!(b.status()["position"], 480);
    }

    #[test]
    fn a_stall_may_be_tried_again_and_clears_when_the_position_moves() {
        let mut b = bridge();
        b.note_trouble(OutputTrouble::Stalled);
        assert!(b.status()["trouble"].as_str().unwrap().contains("stopped asking"));
        b.call("transport.play", json!({})).unwrap();
        let s = wait(&mut b, |s| s["trouble"].is_null());
        assert!(s["trouble"].is_null(), "the moving position clears the stall: {s}");
        assert_eq!(s["playing"], true);
    }

    #[test]
    fn a_selection_plays_to_its_end_and_stops() {
        let mut b = bridge();
        b.engine.session_mut().edit.selection = Range { start: 0, end: 2_400 };
        b.call("transport.play_selection", json!({})).unwrap();
        let s = wait(&mut b, |s| s["playing"] == false);
        assert_eq!(s["playing"], false, "{s}");
        assert!(s["position"].as_i64().unwrap() >= 2_400, "{s}");
    }

    #[test]
    fn a_new_session_stops_playback_and_record_is_refused() {
        let mut b = bridge();
        b.call("transport.play", json!({"from": 48_000})).unwrap();
        assert_eq!(b.status()["playing"], true);
        b.call("session.new", json!({})).unwrap();
        let s = b.status();
        assert_eq!((s["playing"].as_bool(), s["position"].as_i64()), (Some(false), Some(0)), "{s}");
        assert!(!b.player().is_playing());
        let e = b.call("transport.record", json!({})).unwrap_err();
        assert_eq!(e.code, Code::Unsupported, "{e:?}");
    }
}
