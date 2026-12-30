# AURUM

A fast, lightweight, high-fidelity music player built with [Rust](https://www.rust-lang.org/) & [Slint](https://slint.dev/), optimized for old hardware.

![AURUM library: 216 albums, one folder each](screenshot.avif)

Fork of [slix-player](https://github.com/cetra3/slix-player) featuring a re-architected audio engine with on-the-fly DSD playback, zero-allocation waveform rendering, and click-free state transitions. Verified across Arch Linux, macOS, and Desert OS on resource-constrained hardware.

![AURUM on Desert OS, with the Mendoza Andes behind it](screenshot-mendoza.avif)

*AURUM on Desert OS. The wallpaper is the Mendoza Andes, from a family day out.*

---

## Overview

AURUM plays FLAC, MP3, M4A/ALAC, and DSD (DSF / DFF) through a single, self-contained Rust audio pipeline — with no VLC, FFmpeg, or external decoders required.

### Key Highlights

- **Unified Rust Audio Engine:** Powered by [`Symphonia`](https://github.com/pdeljanov/Symphonia) for PCM formats, BRÚGV, a custom rational polyphase Kaiser resampler that carries PCM across sample rates (measured: 0.000 dB gain, worst spur about -122 dBc where rodio's linear interpolation gave -5.7 dBc at 19 kHz), and CRIBA, a custom DSD decimator (5th-order CIC with byte-moment tables feeding a 192-tap Kaiser polyphase FIR), for DSD.
- **Streaming DSD-to-PCM:** Real-time decoding for DSD64, DSD128, DSD256, and DSD512 without full-file pre-conversion or disk caching. DSD512 was verified with a real file on a 2012 Mac Mini under load.
- **Native DSD where the DAC accepts it (Linux):** With the new audio engine (`AURUM_ENGINE=1`), exclusive mode switched on for the DAC in Settings and the volume at maximum, AURUM plays DSD natively through ALSA when the DAC accepts that rate. Otherwise it converts to PCM with CRIBA and says so on screen. Without the new engine, DSD is always converted to PCM and there is no such notice.
- **Isolated DSD Pipeline:** The DSD engine initializes exclusively during DSF / DFF playback and drops cleanly when switching back to PCM formats. Every source is brought to the output rate chosen in Settings (48 to 384 kHz, see Output Rate below), keeping the output clock steady without extra session resampling and preventing playback speed anomalies across format transitions. Seeking inside a DSD track works like in any other format, and the saved position is restored on startup.
- **Zero-Overhead Waveforms:** Deterministic peak generation with zero double-decoding and negligible CPU impact, delivering a consistent UI across all supported formats.
- **Click-Free Transitions:** 30 ms fade-in and 50 ms fade-out envelopes prevent audio pops during automatic track changes.
- **Built for Legacy Hardware:** Benchmarked on a 2012 Mac Mini. DSD128 playback dropped from ~31% of one core for decoding alone (previous engine) to ~14% total including UI with CRIBA, and the small track-start pop and occasional micro-freezes under load are gone.
- **Watched Library Roots:** Add one or more root folders and AURUM indexes every album folder under them into a cover grid with format, sample rate, channels, and year. Roots are remembered by disk identity: unplug the drive and its albums stay listed as unavailable instead of being purged; plug it back in and they return. Rescan picks up new albums, and the whole index can be emptied from the folders panel without touching a single music file.
- **Two Languages, Live:** The interface speaks English (London) and Castellano (Río de la Plata), switchable at any moment without restarting. Technical terms stay technical in both.
- **Lyrics & Session Resume:** Embedded lyrics shown in sync, and the session (folder, track, position, volume, shuffle, repeat) restored on startup via [`fjall`](https://fjall-rs.github.io/).

---

## Supported Formats

| Format | Specifications & Notes |
| :--- | :--- |
| **FLAC** | 16 / 24-bit, up to 192 kHz |
| **MP3** | All standard bitrates (CBR / VBR) |
| **M4A / ALAC** | Decoded natively via Symphonia |
| **DSF / DFF** | DSD64, DSD128, DSD256, DSD512, stereo, 44.1 kHz family (auto-detected; native output under the conditions above, otherwise real-time decimation by CRIBA to PCM). DST-compressed DFF is not supported; unsupported layouts or rates are rejected with an error rather than decoded incorrectly |

---

## Installation

### Debian / Ubuntu (`.deb`)

Download the `v1.3.0` release (`aurum_1.3.0_amd64.deb`) from the [Releases page](https://github.com/SSOROZCO/AURUM/releases/tag/v1.3.0):

```bash
sudo dpkg -i aurum_1.3.0_amd64.deb
aurum
```

### Build from Source

Ensure you have a recent Rust toolchain (`rustc` / `cargo`) installed:

```bash
git clone https://github.com/SSOROZCO/AURUM.git
cd AURUM
cargo build --release
./target/release/aurum
```

> **Note:** Since 1.0.3 the binary, state directory (`~/.local/state/aurum`), desktop entry, and MPRIS identity are all `aurum`. Existing slix-player state is migrated automatically on first launch; the original data is left untouched.

---

## Usage

Add your music folders from the gear panel in the Library view. AURUM scans each root recursively, one album per folder, extracts metadata and cover art (embedded tags first, local image files as fallback), and keeps the index in fjall, so later starts are instant. Open Folder (<kbd>Ctrl</kbd>+<kbd>O</kbd>) still plays any folder directly, library or not.

### Output Rate

Settings has an output rate selector, from 48 to 384 kHz, applied on
restart. PCM is resampled by BRÚGV; DSD that is not played natively is
decoded by CRIBA (to 48 or 88.2 kHz) and brought to the chosen rate by
BRÚGV. For a 44.1 kHz and DSD library the
176.4 / 352.8 kHz family is the natural fit; for 48 / 96 kHz
material, 192 / 384 kHz.

On PipeWire there is a catch: by default `clock.allowed-rates` is
only `[48000]`, so a stream opened at 192 kHz is quietly resampled
to 48 kHz inside the server and the DAC never sees 192. AURUM
detects this (when `pw-metadata` is available) and warns in Settings. To let the graph actually
switch rates, allow them permanently:

```ini
# ~/.config/pipewire/pipewire.conf.d/10-allowed-rates.conf
context.properties = {
    default.clock.allowed-rates = [ 44100 48000 88200 96000 176400 192000 352800 384000 ]
}
```
Then restart the audio services
(`systemctl --user restart pipewire pipewire-pulse wireplumber`)
or log in again. For a quick test without the file:
`pw-metadata -n settings 0 clock.allowed-rates "[ 44100 48000 192000 384000 ]"`.
Note that PipeWire only switches the graph rate while devices are
idle, and rate switching is off by default partly because of
Bluetooth and kernel quirks, so trim the list to what your DAC
really supports.

### Keyboard Shortcuts

| Shortcut | Action |
| :--- | :--- |
| <kbd>Space</kbd> | Play / Pause |
| <kbd>←</kbd> / <kbd>→</kbd> | Seek backward / forward 5 seconds |
| <kbd>Shift</kbd> + <kbd>←</kbd> / <kbd>→</kbd> | Seek backward / forward 30 seconds |
| <kbd>0</kbd> – <kbd>9</kbd> | Jump to 0% – 90% of track duration |
| <kbd>Home</kbd> | Restart current track |
| <kbd>Ctrl</kbd> + <kbd>←</kbd> / <kbd>→</kbd> | Previous / Next track |
| <kbd>↑</kbd> / <kbd>↓</kbd> | Volume up / down |
| <kbd>M</kbd> | Mute / Unmute |
| <kbd>S</kbd> | Toggle shuffle |
| <kbd>R</kbd> | Cycle repeat mode (`Off` → `All` → `One`) |
| <kbd>L</kbd> | Scroll to currently playing track |
| <kbd>Ctrl</kbd> + <kbd>F</kbd> or <kbd>/</kbd> | Open search filter |
| <kbd>Enter</kbd> *(in search)* | Play first matching result |
| <kbd>Esc</kbd> *(in search)* | Clear and close search |
| <kbd>Ctrl</kbd> + <kbd>O</kbd> | Open music folder |
| <kbd>Ctrl</kbd> + <kbd>Q</kbd> | Quit application |

*On macOS, substitute <kbd>Cmd</kbd> for <kbd>Ctrl</kbd>.*

---

## Architecture & DSD Pipeline

These steps describe the PCM path: the default engine, and any DSD that is not played natively.

1. **Header Parsing:** DSF / DFF headers are inspected for stream sample rate, channel layout, and total duration.
2. **CRIBA Decimation:** The 1-bit DSD stream passes through a 5th-order CIC decimator with byte-moment tables feeding a 192-tap Kaiser polyphase FIR with exact CIC droop compensation. Two modes: 48 kHz out (passband -0.07 dB at 19 kHz, aliasing below -133 dB) and a high mode at 88.2 kHz used when the output rate allows it (flat within +0.01 dB to 35 kHz, alias rejection -136 to -149 dB). The same audio in DSF and DFF containers produces bit-identical output.
3. **Rate Normalization:** PCM and decimated DSD are resampled by BRÚGV to the output rate chosen in Settings before handing buffers to [`rodio`](https://github.com/RustAudio/rodio), so the mixer clock never changes between tracks. Output uses a buffer of about 85 ms (4096 frames at 48 kHz, scaled with the rate) for stability on resource-constrained hardware, falling back to the default sink if a device rejects it.
4. **Teardown & Isolation:** Upon track change, the `DsdStream` instance is dropped cleanly, ensuring sample-rate isolation between DSD and standard PCM tracks.

---

## Stack

- **UI Framework:** [Slint](https://slint.dev/)
- **Audio Decoding:** [Symphonia](https://github.com/pdeljanov/Symphonia) for PCM; custom BRÚGV (polyphase resampler, Faroese for bridge) for sample-rate conversion; custom `DsdStream` + CRIBA (DSD decimator) for DSF / DFF
- **Audio Output:** [rodio](https://github.com/RustAudio/rodio)
- **Storage & Cache:** [fjall](https://fjall-rs.github.io/)
- **OS Media Controls (MPRIS / SMTC / Now Playing):** [souvlaki](https://github.com/Sinono3/souvlaki)

---

## License

See [LICENSE](LICENSE) for details.
