# AURUM

A fast, beautiful music player in Rust + Slint, optimized for old hardware.

AURUM plays FLAC, MP3, M4A, and DSD (DSF/DFF) with a single Rust engine. No VLC, no ffmpeg, no second engine.

## What makes AURUM different

- **Single Rust engine** — Symphonia for PCM formats + custom `DsdStream` for DSD. One path, no fallbacks.
- **Streaming DSD-to-PCM** — DSD64 / DSD128 / DSD256 / DSD512 are decoded on the fly, no full-file conversion, no cache. This is streaming DSD-to-PCM decoding, not Native DSD / DoP bit-perfect output.
- **Isolated DSD** — DSD is enabled only while a DSF/DFF track is playing. When you switch to FLAC/MP3/M4A, the DSD engine turns off completely. DSD output is resampled internally to 48 kHz, so the mixer never stays at 176.4 kHz and the next track never plays chipmunk/fast.
- **Same UI for every format** — Same waveform, same layout, same experience. Only a small badge shows the format.
- **Optimized for old hardware first** — Tested on a 2012 Mac Mini, 15 GB RAM. If it runs well there, it runs anywhere. Fixed 256-tap FIR, `target-cpu=native` release build, lightweight deterministic waveform with 0 CPU double decode.
- **Anti-pop** — 30 ms fade-in / 50 ms fade-out on track change.
- **Folder-based library** — One album per folder, expandable song lists, like Strawberry. Cover art from embedded art first, then any image in the album folder. Lyrics when available.

## Supported formats

| Format | Notes |
| --- | --- |
| FLAC | 16/24-bit, up to 192 kHz |
| MP3 | All common bitrates |
| M4A / ALAC | Via Symphonia |
| DSF / DFF | DSD64, DSD128, DSD256, DSD512, auto-detected, streaming DSD-to-PCM to 48 kHz |

## Install (.deb)

Download `aurum_1.0.1_amd64.deb` from [Releases](https://github.com/SSOROZCO/AURUM/releases/tag/v1.0.1):

```bash
sudo dpkg -i aurum_1.0.1_amd64.deb
aurum
```

## Build from source

    git clone https://github.com/SSOROZCO/AURUM.git
    cd AURUM
    cargo build --release
    ./target/release/slix-player

The binary is still named slix-player internally for compatibility. The window, MPRIS name, desktop file, and icon all say AURUM.

## How DSD works (technical)

1. DSF/DFF header is parsed for sample rate, channels, and duration.
2. DSD 1-bit stream is decimated with a fixed 256-tap FIR low-pass filter.
3. The 176.4 kHz PCM stream is resampled internally to 48 kHz with linear interpolation.
4. The 48 kHz PCM stream is sent to the audio mixer. The mixer never sees 176.4 kHz.
5. On track change, the DSD engine is dropped and the original path is used for FLAC/MP3/M4A.

This isolation is intentional: it prevents the classic bug where a DSD track leaves the mixer at 176.4 kHz and the next MP3/FLAC track plays fast/chipmunk.

## v1.0.1 changelog

- FIX: DSD isolated to 48 kHz internal resample. FLAC/MP3 after DSD no longer play chipmunk.
- FIX: DSD engine turns off when switching to FLAC/MP3/M4A.
- Packaging: .deb 1.0.1 with correct description and binary.

## Roadmap (v1.1)

- Settings wheel with backgrounds: default mountains, Slint-drawn, dark-only. Optional image backgrounds later.
- AVIF deferred: extra decoder / CPU cost.

## License

See LICENSE.
