# AURUM

A fast, lightweight, high-fidelity music player for Linux built with [Rust](https://www.rust-lang.org/) & [Slint](https://slint.dev/), optimized for old hardware.

![AURUM library: albums in a cover grid, one folder each](screenshot-library.avif)

Fork of [slix-player](https://github.com/cetra3/slix-player) featuring a re-architected audio engine with on-the-fly DSD playback, zero-allocation waveform rendering, and click-free state transitions. Its audio engine is BYLGJA. AURUM runs on Linux only: building it for any other system stops with an error. Verified on Arch Linux and Desert OS on resource-constrained hardware.

![AURUM on Desert OS, playing native DSD over the Libertad background](screenshot-desktop.avif)

*AURUM on Desert OS. Native DSD and an exclusive DAC.*

---

## Overview

AURUM plays FLAC, WAV, MP3, M4A (AAC / ALAC), Ogg Vorbis, and DSD (DSF / DFF) through one single engine, and it is our own: BYLGJA. No Rodio, no VLC, no FFmpeg, no GStreamer, no external decoders.

### Key Highlights

- **BYLGJA, one audio engine:** [`Symphonia`](https://github.com/pdeljanov/Symphonia) decodes PCM, BRÚGV (a custom rational polyphase Kaiser resampler; measured 0.000 dB gain, worst spur about -122 dBc) converts rates when the exclusive route needs it, and CRIBA (a custom DSD decimator: 5th-order CIC with byte-moment tables feeding a 192-tap Kaiser polyphase FIR) handles DSD. Every track shows the path it actually took.
- **Honest Now Playing:** Album and year beneath the title, read from the tag itself, even the ID3 embedded within DSF and DFF files, with messy rip tags tidied on display and your files never modified. Beneath the verdict, the real DAC is named, and whether it is held exclusively. If PipeWire ever passes 100%, AURUM warns you and offers to bring it back to unity.
- **Streaming DSD-to-PCM:** Real-time decoding for DSD64, DSD128, DSD256, and DSD512 without full-file pre-conversion or disk caching. DSD512 was verified with a real file on a 2012 Mac Mini under load.
- **Native DSD where the DAC accepts it:** With exclusive mode switched on for the DAC in Settings and the volume at maximum, AURUM plays DSD natively through ALSA when the DAC accepts that rate. Otherwise it converts to PCM with CRIBA and says so on screen.
- **Shared and exclusive routes:** By default audio goes through PipeWire at the rate of the file, and PipeWire converts it if it has to; this needs the PipeWire ALSA plugin (`pipewire-alsa` on most distributions). Exclusive mode, opt-in per DAC, opens `hw:` directly. Seeking inside a DSD track works like in any other format, and the saved position is restored on startup.
- **Zero-Overhead Waveforms:** Deterministic peak generation with zero double-decoding and negligible CPU impact, delivering a consistent UI across all supported formats.
- **Click-Free Transitions:** DSD converted by CRIBA gets 30 ms fade-in and 50 ms fade-out envelopes, preventing audio pops during automatic track changes.
- **Built for Legacy Hardware:** Benchmarked on a 2012 Mac Mini. DSD128 playback dropped from ~31% of one core for decoding alone (previous engine) to ~14% total including UI with CRIBA, and the small track-start pop and occasional micro-freezes under load are gone.
- **Watched Library Roots:** Add one or more root folders and AURUM indexes every album folder under them into a cover grid with format, sample rate, channels, and year. Roots are remembered by disk identity: unplug the drive and its albums stay listed as unavailable instead of being purged; plug it back in and they return. Rescan picks up new albums, and the whole index can be emptied from the folders panel without touching a single music file.
- **Two Languages, Live:** The interface speaks English (London) and Castellano (Río de la Plata), switchable at any moment without restarting. Technical terms stay technical in both.
- **Lyrics & Session Resume:** Embedded lyrics shown in sync, and the session (folder, track, position, volume, shuffle, repeat) restored on startup via [`fjall`](https://fjall-rs.github.io/).

---

## Supported Formats

| Format | Specifications & Notes |
| :--- | :--- |
| **FLAC** | 16 / 24-bit, up to 384 kHz |
| **MP3** | All standard bitrates (CBR / VBR). Encoder padding is not trimmed (no gapless) |
| **WAV** | 8 / 16 / 24 / 32-bit integer and 32-bit float. 64-bit float is converted to 32-bit and declared on screen. ADPCM, A-law and µ-law are not supported, and the screen says so |
| **Ogg Vorbis / AAC** | Decoded via Symphonia |
| **M4A / ALAC** | Decoded natively via Symphonia |
| **DSF / DFF, native** | Stereo, 44.1 kHz family. Played natively when the DAC declares the rate (DSD64 and beyond); the ceiling is the DAC, not AURUM |
| **DSF / DFF, CRIBA to PCM** | DSD64 to DSD1024, stereo, 44.1 kHz family. When the DAC cannot accept it natively, CRIBA decimates to PCM in real time, benchmarked at DSD1024 on a 2012 Mac mini. DST-compressed DFF is not supported; unsupported layouts or rates are rejected with an error rather than decoded incorrectly |

---

## Installation

### Debian / Ubuntu (`.deb`)

Download the `v1.5.0` release (`aurum_1.5.0_amd64.deb`) from the [Releases page](https://github.com/SSOROZCO/AURUM/releases/tag/v1.5.0):

```bash
sudo apt install ./aurum_1.5.0_amd64.deb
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

### DSD Conversion Rate

Settings has a rate selector, applied on restart. It is only used when DSD is
converted to PCM: CRIBA delivers 88.2 kHz when the selected rate is 88.2 kHz or
higher, and 48 kHz otherwise. PCM files keep their own rate.

On the shared route PipeWire may still convert the rate: by default
`clock.allowed-rates` is only `[48000]`. To let the graph switch rates, allow
them permanently:

```ini
# ~/.config/pipewire/pipewire.conf.d/10-allowed-rates.conf
context.properties = {
    default.clock.allowed-rates = [ 44100 48000 88200 96000 176400 192000 352800 384000 ]
}
```
Then restart the audio services
(`systemctl --user restart pipewire pipewire-pulse wireplumber`)
or log in again. PipeWire only switches the graph rate while devices are idle,
so trim the list to what your DAC really supports.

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
| <kbd>Ctrl</kbd> + <kbd>,</kbd> | Open Settings |
| <kbd>Ctrl</kbd> + <kbd>Q</kbd> | Quit application |

---

## Architecture & DSD Pipeline

1. **Header Parsing:** DSF / DFF headers are inspected for stream sample rate, channel layout, and total duration.
2. **Route:** BYLGJA takes the best route the DAC and the settings allow: native DSD or bit-exact PCM over `hw:` in exclusive mode, otherwise the shared route through PipeWire.
3. **CRIBA Decimation:** When DSD is not played natively, the 1-bit stream passes through a 5th-order CIC decimator with byte-moment tables feeding a 192-tap Kaiser polyphase FIR with exact CIC droop compensation. Two modes: 48 kHz out (passband -0.07 dB at 19 kHz, aliasing below -133 dB) and a high mode at 88.2 kHz (flat within +0.01 dB to 35 kHz, alias rejection -136 to -149 dB). The same audio in DSF and DFF containers produces bit-identical output.
4. **Rate Conversion:** BRÚGV is used only when the exclusive route cannot run at the rate of the source.
5. **Verdict:** The screen reports what was negotiated and measured, and why a route is not bit-perfect.

---

## Stack

- **UI Framework:** [Slint](https://slint.dev/)
- **Audio Decoding:** [Symphonia](https://github.com/pdeljanov/Symphonia) for PCM; custom BRÚGV (polyphase resampler, Faroese for bridge) for sample-rate conversion; custom `DsdStream` + CRIBA (DSD decimator) for DSF / DFF
- **Audio Output:** BYLGJA over ALSA (`hw:` for exclusive mode, the PipeWire plugin for the shared route)
- **Storage & Cache:** [fjall](https://fjall-rs.github.io/)
- **OS Media Controls (MPRIS):** [souvlaki](https://github.com/Sinono3/souvlaki)

---

Maintained by [Sergio Sebastián Orozco](https://github.com/SSOROZCO).

*Made in Mendoza. Mate in hand, the Andes behind, no unnecessary dependencies.*

---

## License

See [LICENSE](LICENSE) for details.
