# Milkwood

Open-source audio mixer for small productions: radio, podcasts and audio
drama. Several USB interfaces in one show, each on its own clock, mixed by one
lean native app. Written in Rust.

Status: early. The mixer runs and records, but it has only been exercised
against simulated devices so far. Expect rough edges on real hardware.

## What works

- Any number of input devices at once, aligned to the output device's clock by
  adaptive resampling (no aggregate device, no PipeWire required)
- Up to 64 mono or stereo channels: gain, polarity, high-pass, gate, 4-band
  EQ, compressor, de-esser, pan, mute, PFL, fader
- Up to 16 aux buses with pre- or post-fader sends
- Automatic soundcheck per channel: speak for a few seconds, and gain,
  high-pass, EQ, gate, compressor and de-esser are set, with plain-language hints about clipping, low
  level, noise and mains hum
- Program bus with limiter and EBU R128 loudness (momentary, short-term,
  integrated, true peak)
- Multitrack recording: program plus every channel as 24-bit WAV
- Show files (JSON)
- Native UI (egui) made for people who are not sound engineers: each channel
  shows its name, level, fader, Mute and Listen. Source, soundcheck, tone and
  helpers in plain words sit behind Sound, every parameter behind Expert
  settings, and engine, clocks and files behind Technical details
- Server for remote guests ([milkwood-server](https://github.com/8upio/milkwood-server)): invitation links, a guest studio
  in the browser with microphone and speaker check, signaling, TURN
  credentials for coturn or Cloudflare, plans with Stripe billing, and an API
  that mobile apps can use the same way
- Remote guests on mixer channels: a guest who opens their link connects by
  WebRTC (Opus, direct or through TURN), waits in the backstage and goes on a
  channel with one click. Each guest hears the program without their own
  voice (mix-minus) and sees whether they are on air and recorded. Up to 8
  guests at once
- Two file players (MP3, AAC/M4A, FLAC, Ogg Vorbis, WAV, AIFF): play, pause,
  jump by clicking the position bar, time left. A player plays straight to
  the listeners until a channel takes it as its source; from then on it is
  heard through that fader alone.
  Load with the button, by dropping a file on the window, or with `--play`
- Elgato Stream Deck, driven directly over USB without Elgato's software:
  keys for mute, PFL, the players and record that show the mixer's state,
  pages for more channels, and the dials of a Stream Deck + as faders
- Recordings are Broadcast WAV files with the start time of the take, so a
  DAW can place all tracks at their original position
- Show planner in the mixer, stored on the server: sign in with an account,
  plan shows with a rundown, invite guests, see who waits in the backstage

## Not there yet

- Stream Deck, MIDI and other control surfaces
- Stable device identity from serial numbers (devices are matched by name)
- Library and playlists for the players, automatic start of the next file
- A configurable Stream Deck layout; today the keys are assigned by the
  deck's size
- Presenter aids: teleprompter, filler-word warning and removal, fact check
- Local recording on the guest's side with upload, chat and talkback
- A TURN relay on the mixer's side: a mixer behind a symmetric NAT may not
  reach every guest
- Per-app audio capture and virtual microphones

## Download

Ready-made builds for macOS, Windows and Linux are on the
[releases page](https://github.com/8upio/milkwood/releases/latest).

## Build and run

```sh
# Linux needs the ALSA headers: sudo apt install libasound2-dev
# Linux also needs the udev headers for the Stream Deck: sudo apt install libudev-dev
# All systems need CMake and a C compiler (for the bundled Opus codec)
cargo run --release -p milkwood            # the mixer
cargo run --release -p milkwood -- devices # list audio devices
```

Press Soundcheck on a channel, speak normally for nine seconds and stay quiet
for three. The dialog offers a few lines to read, in English, German, French
or Spanish, that bring the sounds a check has to hear: pops, hissing s, dark
and nasal ones. Milkwood sets the channel and tells you what it found; Undo restores
the previous settings. The spectral targets are first values and still need
tuning with real voices.

New channels start with the fader down. Pick an input device on a channel,
raise the fader, and watch the device table at the bottom: drift should settle
at a few ppm and underruns should stay at 0.

Outputs: the monitor (program, or PFL while any PFL is on) plays on outputs
1/2 of the output device. Aux bus 1 goes to outputs 3/4, aux bus 2 to 5/6 and
so on, as far as the device has outputs.

## Stream Deck

Plug the deck in; Milkwood finds it, also later, and shows its name in the
header. Quit Elgato's Stream Deck software first: only one program can hold
the device.

| Deck | Top row | Second row | Bottom row |
| --- | --- | --- | --- |
| 15 keys (5 x 3) | Mute 1 to 5 | PFL 1 to 5 | Page back, page forward, Player A, Player B, Record |
| Mini (3 x 2) | Mute 1 to 3 | Page back, page forward, Record | |
| XL (8 x 4) | Mute 1 to 8 | PFL 1 to 8 | Bottom row as above, third row free |
| + (4 x 2 and dials) | Mute 1 to 4 | Page back, page forward, Player A, Record | Dials: fader, press to mute |

The page keys move to the next group of channels. On Linux the deck needs a
udev rule so that a normal user may open it:

```
# /etc/udev/rules.d/70-streamdeck.rules
SUBSYSTEM=="hidraw", ATTRS{idVendor}=="0fd9", TAG+="uaccess"
```

## Remote guests

Guests join from a browser through an invitation link. That takes a
Milkwood server, a separate program for a Linux machine. It never carries
audio: guests connect straight to the mixer, with TURN as a relay of last
resort. The server and its guides are in
[8upio/milkwood-server](https://github.com/8upio/milkwood-server); the
[remote session protocol](docs/remote-protocol.md) is described here.

To use the planner, give the server a login with
`milkwood-server add-user you@example.com`, then open Planner in the mixer and
connect with the server's address. The sign-in is kept in the system's
configuration folder (`milkwood/account.json`) as a token, not as a password.

## Layout

| Path | Contents |
| --- | --- |
| `crates/milkwood-clockbridge` | Ring buffer, drift controller and resampler that move audio between clock domains |
| `crates/milkwood-engine` | Real-time mix engine: channel strips, buses, limiter, meters |
| `crates/milkwood-player` | File players: decoding (symphonia), resampling, transport |
| `crates/milkwood-streamdeck` | Stream Deck control surface: layout, key images, USB |
| `crates/milkwood-remote` | Guest connections: signaling client, WebRTC peers (str0m), Opus |
| `crates/milkwood-audio` | Device streams (cpal), render core, recorder, loudness meter |
| `crates/milkwood-devices` | Device listing and staged device fingerprints |
| `apps/milkwood` | The app: UI and command line |
| `docs` | The remote session protocol |
| `scripts/package.sh` | Builds the download for the platform it runs on |

## How the clock bridge works

Every audio device runs on its own crystal and drifts against the others. One
device, the output, is the clock master. Every other device writes into a
lock-free ring buffer. The buffer's fill level is the error signal of a PI
controller that nudges the resampling ratio by a few ppm.

The raw fill level jumps by a whole block with every callback, so it is
useless as an error signal. Both sides pass the time of their callback, and
the controller works with an estimated fractional fill level.

The resampler is a 4-point Hermite interpolator. That is enough for drift
compensation; a sinc resampler should replace it for broadcast quality.

## Checks

Formatting, lints and tests run locally. GitHub only builds the workspace on
Linux, macOS and Windows.

```sh
scripts/ci.sh                        # fmt, clippy, tests
git config core.hooksPath .githooks  # run it before every push
```

## The name

Milkwood is named after *Under Milk Wood*, Dylan Thomas's "play for voices".
It was written for radio and first broadcast by the BBC in 1954: one day in
a small Welsh seaside town, told by narrators and several dozen
characters with nothing but voices and sound. That is the kind of production
this mixer is built for.

## License

Licensed under either of the [Apache License, Version 2.0](LICENSE-APACHE)
or the [MIT license](LICENSE-MIT), at your option.

Unless you explicitly state otherwise, any contribution intentionally
submitted for inclusion in Milkwood by you, as defined in the Apache-2.0
license, shall be dual licensed as above, without any additional terms or
conditions.
