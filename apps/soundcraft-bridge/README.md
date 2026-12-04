# soundcraft-bridge

The headless SoundCraft backend of Wild Animal's DAW: a child of the Intuition app's engine (in Trickfilm, Wild Animal's studio repository), which passes its commands through as Intuition commands. It runs upstream's engine without a window, plays through a real-time `playback::Player` on an output device, and answers a line protocol shaped after the app kit's wire (version 1; the differences are under [Wire](#wire)) over stdio, and over TCP with `--control`. Its command table is shaped like every app's: `noun.verb` names, JSON arguments and results, errors as a code and a message, and `commands.list` describing them all.

## Spawning it

The binary is `target/release/soundcraft-bridge` in this checkout (the engine looks for it beside its own checkout, at `../soundcraft/target/release/soundcraft-bridge`, or at `SOUNDCRAFT_BRIDGE`). Build it with `cargo build --release -p soundcraft-bridge`.

```js
const bridge = spawn(binPath, ["--device", "MacBook Pro Speakers", "--buffer", "256"], { stdio: ["pipe", "pipe", "pipe"] });
```

- **stdin** takes one JSON call per line; **stdout** gives the `ready` line, then one JSON reply per line, in call order; **stderr** is the log. Read stdout line by line and match replies to calls by `id`. Calls may be pipelined.
- **Closing stdin ends the bridge** (exit 0), also with `--control`: the spawning process owns its lifetime, and an orphaned bridge never holds the audio device. `bridge.quit` ends it too, after its reply.
- **Calls are handled one at a time, on one thread.** A long command (`file.bounce_mix`, a plugin scan, `file.import_audio`) holds every other call, `transport.status` included, from every client until it is done. A client that pipelines calls must read replies concurrently with writing, or a full pipe stalls both ends.
- Startup to the first reply is about 15 ms with `--no-audio` and about 0.6 s when opening a Bluetooth output. The first run of a freshly built binary takes about 0.5 s longer while macOS scans it.
- **Our plugins are there from the start:** `wa_eq7` and `wa_compressor` (`crates/wild-animal-plugins`) are registered before the engine opens, so `engine.plugins` lists them beside upstream's and `mix.insert` takes them by id.
- Third-party plugins run in the bridge's process; one that prints to stdout would put a non-JSON line on the protocol channel. A reader of stdout therefore skips any line that does not parse as a JSON object with an `id` or an `event`, and logs it.

## Flags

| Flag | Meaning |
|---|---|
| `--device NAME` | The output device, by its exact name as `audio.devices` lists it. Default: the system's default output. An unknown name exits 3 with the list of outputs on stderr. |
| `--buffer FRAMES` | The device buffer in frames: 16 to 8192 and inside the device's range (`buffer_min` to `buffer_max` in `audio.devices`). Default: the device's own. A buffer the device refuses exits 3. |
| `--no-audio` | Open no device. The transport and the mix run in real time on upstream's silent clock. Takes no `--device` or `--buffer`. |
| `--control PORT` | Also serve the protocol on `127.0.0.1:PORT`; `0` picks a free port, announced on stderr as `SOUNDCRAFT_CONTROL_PORT=<port>`. |
| `--help`, `--version` | Print and exit 0. |

`--device` and `--buffer` are checked against the device list before any output opens. `SOUNDCRAFT_BRIDGE_LOG` sets the log level: `error`, `warn`, `info` (default), `debug`, `trace` or `off`.

## Exit codes

| Code | Meaning |
|---|---|
| 0 | stdin closed, or `bridge.quit` |
| 1 | stdin or stdout failed (the reason is on stderr) |
| 2 | bad arguments |
| 3 | the audio output was refused: unknown device, buffer out of range or refused by the device, no output could be opened at all, or the opened stream would not start (the bridge never falls back to silence on its own) |
| 4 | the control port could not be bound |
| 5 | our plugins (`crates/wild-animal-plugins`) could not be registered: an id clash, a build error of ours |
| 101 | a panic outside an engine command (a panic inside an engine command is caught and answered as an error reply) |

## Wire

```json
{"event": "ready", "data": {"wire": 1, "door": "soundcraft-bridge", "pid": 4242, "via": "stdio", "commands": ["commands.list", "transport.status", "..."]}}
{"id": "c1", "name": "track.new", "args": {"count": 2, "format": "stereo"}}
{"id": "c1", "value": {"tracks": [2, 3]}}
{"id": "c2", "name": "mix.volume", "args": {"track": "Nope", "db": -6}}
{"id": "c2", "error": {"code": "bad_args", "message": "bad parameters for `mix.volume`: no track named `Nope`"}}
```

- The `ready` line opens every connection (stdio, and each TCP connection): the wire version and every command name.
- A call is `{id, name, args}`. `id` is any JSON value and comes back unchanged; `args` is a JSON object and may be left out.
- A reply is `{id, value}` or `{id, error: {code, message}}`. The codes: `wire` (the line is not a call: not JSON, not UTF-8, too long, no `name`, `args` not an object; answered with `"id": null` when no id could be read), `busy` (too many control connections), `unknown_command`, `bad_args`, `disabled` (the session's state does not allow it: no tracks, no selection), `not_found`, `io`, `unsupported` (recording, anything needing a window), `output_down` (a play command while the output is down), `internal` (a panic inside an engine command, caught).
- A call line is at most about 86 MiB (room for the largest plugin state `mix.insert_state` carries). A line over that, or one that is not UTF-8, is skipped up to its newline and answered with a `wire` error; the stream and the connection go on with the next line, on stdio and on TCP alike.

### Where it differs from the kit's wire 1

The `ready` line says wire 1, but a kit client cannot talk to the bridge yet: it waits for a reply's `ok` field and drops the connection on the first reply. Each difference, to be closed before the Intuition engine spawns the bridge:

- A reply carries no `ok`; the kit's is `{id, ok: true, value}` or `{id, ok: false, error: {code, message}}`.
- `commands.list` gives no `door`, and each command's `args` is text (`"{}"` or the engine's parameter description); the kit's is an object.
- `id` may be any JSON value, and a call without one still runs and is answered with `"id": null`; the kit takes a string `id` only and answers anything else with a `wire` error.
- A call line may be about 86 MiB; the kit's limit is 1 MiB (`max_call_bytes`), larger input travelling as a file.
- A reply is UTF-8 with its non-ASCII characters as they are (a track name, a plugin's text); the kit's wire is ASCII only, every other character escaped as `\uXXXX`.
- Calls run one at a time (see Spawning it); in the kit each call runs on its own, so a slow call never delays a fast one.
- `busy` refuses a control connection over the cap, and is sent before any `ready` line, which a kit client never reads; in the kit `busy` means a job is running.

## Commands

Every engine command by its own name (about 480: `session.new`, `file.import_audio`, `track.new`, `mix.volume`, `mix.insert`, `file.bounce_mix`, `tempo.*`, `transport.play`, ...), and the bridge's own below. `commands.list` gives each one's name, summary, argument shape and whether it changes the session. Transport commands reach the player before their reply.

| Command | Args | Value |
|---|---|---|
| `commands.list` | `{}` | `{commands: [{name, summary, args, mutates}]}`, the bridge's own first. |
| `transport.status` | `{}` | See below (in place of the engine's command of that name). |
| `transport.play` | `{from?: position}` | `{}`. Plays from `from`, else from the edit selection: a selection range plays to its end (with pre and post roll when on) or loops with loop playback; an insertion point plays on until `transport.stop`. |
| `transport.stop` | `{}` | `{}`. The position stays where playback stopped. |
| `transport.locate` | `{at: position}` | `{"at": samples}`. Moves the playhead, while playing too. A selection that contains `at` is kept; otherwise the edit insertion point moves to `at`. |
| `transport.toggle`, `transport.pause`, `transport.play_selection`, `transport.half_speed`, `transport.rtz`, `transport.go_to_end`, `transport.rewind {seconds?}`, `transport.fast_forward {seconds?}` | as the engine commands | as the engine commands |
| `transport.record` | | `unsupported`: the bridge does not record yet. |
| `session.inspect` | `{detail?: "summary" \| "full"}` | The document: tracks, clips, inserts, sends, routing, automation, markers, sources, selection, transport. |
| `audio.devices` | `{}` | `{system, outputs: [{name, is_default, max_channels, sample_rates, buffer_min, buffer_max, buffer_sizes}]}` for the default audio system (CoreAudio on macOS). `buffer_min` and `buffer_max` are `null` when the device does not report a range (a requested buffer is then tried anyway); `system` is `""` and `outputs` empty when no audio system exists. |
| `engine.parity` | `{}` | Upstream's parity report. |
| `bridge.quit` | `{}` | `{}`, then the bridge exits 0. |
| `ui.*` | | `unsupported`: the bridge has no window. |

While the output is in trouble (see `trouble` below), `transport.play`, `transport.toggle`, `transport.play_selection` and `transport.half_speed` fail with `output_down`, naming it; `transport.stop` and `transport.locate` still work. `transport.play {from}` starts at `from` and plays on, ignoring the edit selection (its end and its loop), as upstream's app does; while playing it moves the playback to `from`.

Positions in args are samples (`96000`), seconds (`{"seconds": 2.5}`) or a time string (`"bars_beats:5|1|000"`, `"min_secs:0:12.500"`, `"timecode:00:00:10:00"`, `"samples:48000"`).

### `transport.status`

```json
{
  "playing": true,
  "recording": false,
  "position": 72704,
  "seconds": 1.5147,
  "sample_rate": 48000,
  "speed": 1.0,
  "musical": {"tempo": 90.0, "numerator": 3, "denominator": 4, "quarters": 9.5, "bar": 2, "bar_start": 8.0,
              "loop": {"start": 96000, "end": 288000, "start_seconds": 2.0, "end_seconds": 6.0, "start_quarters": 4.0, "end_quarters": 11.0}},
  "device": {"name": "MacBook Pro Speakers", "sample_rate": 44100, "buffer": 256, "channels": 2, "silent": false, "resampling": true},
  "trouble": null
}
```

- `position` is in **session samples** (at `sample_rate`, the session's rate), read from the player. It is the **render head**: it leads what is audible by the device latency plus the audio already rendered and waiting in the player's buffer, so a page that draws a playhead from it runs early by that much (tens of milliseconds on a Bluetooth output). While playing it advances in steps of the render quantum: about the device callback's size converted to session samples (`buffer * sample_rate / device_rate`, at most 512, and the silent clock's steps follow its 10 ms wake), not a fixed 512. Poll it at the page's frame rate and interpolate between steps by wall time if smoother motion is needed. The engine's own transport (`session.inspect`) holds the same `playing` and `position`.
- `musical` is the place on the session's tempo map as every plugin is told it, worked out by the mixer's own `transport_at` for `position`: the tempo (quarter notes per minute) and meter there, the position in quarter notes, the bar (0 for the first) and its start in quarters, and the loop playback goes round (`null` unless it loops), in samples, seconds and quarters. Hosted AU, VST3 and CLAP plugins are handed the same struct, each in its format's terms, once per block (at most 512 samples, about 11 ms at 48 kHz) at the block's start: a block that spans a tempo change gives its plugins the tempo of its start (CLAP's `tempo_inc` stays 0).
- `device.sample_rate` is the rate the device runs at. When it differs from the session's, `device.resampling` is `true` and the player converts by **linear interpolation without a low-pass filter**, so content near the top of the band aliases audibly; set the session to the device's rate (or the device to the session's) for a faithful monitor. Offline bounces never resample this way. `device.buffer` is the buffer in frames when one was asked for and accepted, `null` when the device runs at its own default (cpal does not report that size). `device.silent` is true with `--no-audio`.
- `trouble` is `null`, or a message saying why the output stopped; the transport is stopped when it is set, and play commands are refused while it stands. The strings:
  - `` `<device>` was disconnected ``: the device went away. Final: every play command fails with ``the audio output is down (...); restart the bridge``.
  - `the audio engine hit an internal error`: a block panicked and the output stays silent. Final, as above.
  - `` `<device>` stopped asking for audio ``: the device stopped calling for blocks for 2 s while playing. A play command is tried once more; `trouble` clears when the position then moves, and the transport stops again (`trouble` stays) if it does not move within 1.5 s.

## TCP (`--control`)

- The port listens on `127.0.0.1` only and has **no authentication**: any local process can drive the bridge, and any connection may send `bridge.quit`, which ends the bridge for everyone.
- At most 16 connections are served at once. The 17th gets `{"id": null, "error": {"code": "busy", "message": "too many control connections"}}` and is closed. An idle connection holds its slot until its client closes it.
- Each connection opens with its own `ready` line (`"via": "tcp"`), then is call and reply in turn; replies carry the `id`. All clients and stdio share one session and one call thread (see Spawning it).
