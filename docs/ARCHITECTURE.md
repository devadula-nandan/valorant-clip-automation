# Architecture

Two programs that talk only through files:

```
ValorantClipper.exe  (Rust, tray, always running)        ui\ValorantClipper.UI.exe  (C# WinUI 3, Native AOT)
  records, detects, cuts, uploads, overlay                 started only when you open the window
            │                                                          │
            ├── writes  %APPDATA%\ValorantClipper\status.json  ──────► read every second
            ├── writes  <clips>\<match>\match.json             ──────► read by Home / Matches
            ◄── reads   settings.json  (reloaded every 2 s)    ◄────── written on every change
            ◄── reads   commands\*.json (then deletes them)    ◄────── upload, trim, short, delete…
```

The core never depends on the window, so closing it costs nothing while you play. Writes are atomic (temp file + rename).

## Core (`core/src`)

| Module | What it does |
|---|---|
| `main.rs` | Single instance (a second launch opens the window), logging to `log.txt`, dev flags (`--scan`, `--test-record`, `--overlay-demo`), starts the engine thread and runs the tray on the main thread. |
| `engine.rs` | The state machine. Every 100 ms: commands; every 2 s: settings reload, game process watch, shutdown timer. Follows the game log, starts and stops recording, runs detection during live rounds, writes `status.json`. A worker thread processes, uploads, re-cuts and makes Shorts. |
| `gamelog.rs` | Tails `%LOCALAPPDATA%\VALORANT\Saved\Logs\ShooterGame.log`: state transitions (Menus → Pregame → InGame), `Gameplay started` (round start), `OnRoundEnded`, `Match Ended: Completion State`, and the map path. Handles truncation when the game restarts. |
| `recorder.rs` | libobs via libobs-rs. Game capture of the VALORANT window (anti-cheat-compatible hook) with process-only audio, falling back to monitor capture. Hardware encoder with automatic fallback, Hybrid MP4 output (crash-safe). A raw-frame tap delivers the killfeed region (NV12 → BGRA) 4 times a second to the detector. On hybrid-GPU laptops it picks the adapter with the most VRAM so NVENC works. |
| `detect.rs` | Port of Segra's killfeed detector: finds killfeed entries by their pale-yellow highlight border, tells your kills from your deaths by where the highlighted portrait sits, rejects teamkills and flashes, and needs 4 consecutive polls before counting a kill. |
| `clips.rs` | `match.json` model, the clip planner (joins kills closer than `gap`, at most 60 s per clip; quick clips; a kill clip inside a quick clip folds into it), ffmpeg cutting with optional slow-motion, highlights (concat), and vertical Shorts. |
| `youtube.rs` | Installed-app OAuth (loopback redirect + PKCE), resumable uploads in 8 MB chunks with resume after network errors, playlist find-or-create, per-day title numbering. |
| `ui.rs` / `overlay.rs` | Tray icon, hotkeys, notifications; the overlay is a layered, click-through, capture-excluded window drawn with Direct2D, visible only while VALORANT is in front. |
| `settings.rs` | `settings.json` with defaults and range checks. Unknown or wrong-typed fields are dropped one by one, so an old or hand-edited file never resets everything. |
| `sys.rs` | Win32 helpers: game process, launching VALORANT, autostart, keep-awake, shutdown, free space, child processes tied to a job object. |

### Timing

All times in `match.json` are seconds from the start of `match.mp4`. Kill times come from the frame timestamps of the raw-video tap (same clock as the recording), minus 0.3 s for the detector's confirmation delay.

## Window (`ui/`)

WinUI 3 (Windows App SDK 2.7, WinUI-only packages, self-contained), Native AOT. `Core.cs` is the whole file protocol. Pages: Home (live status), Matches, a match (player, timeline, clips, trim, actions), Settings (built from a table of rows).

List rows are built as plain XAML elements instead of binding C# objects to `ItemsSource`: under Native AOT and trimming, custom types in `ItemsSource` fail WinRT marshaling at runtime.

## Dev environment flags

| Variable | Effect |
|---|---|
| `VC_FORCE_MONITOR=1` | Record the monitor instead of the game window. |
| `VC_ENCODER=<obs id>` | Force an OBS encoder, e.g. `obs_x264`, `ffmpeg_nvenc`. |
| `VC_OVERLAY_CAPTURABLE=1` | Let screenshots capture the overlay. |
| `VC_OVERLAY_DEMO=1` | Show the overlay without the game in front. |

## Packaging

`build.py` builds both programs and assembles `dist/ValorantClipper/` with only the OBS pieces used: 7 plugins (capture, process audio, NVENC/QSV/x264/FFmpeg encoders, outputs), no OpenGL, Lua or Qt files, no debug symbols.
