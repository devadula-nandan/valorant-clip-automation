# Valorant Clipper

Records your VALORANT matches and automatically clips **your kills**, multi-kills (2K, 3K, 4K, ACE) and quick-saves, joins them into a highlights video and uploads it to YouTube. It sits in the tray and needs no attention while you play.

- **Automatic kill clips.** Your kills are detected from the killfeed in the recorded frames (no memory reading, no game files touched). Kills close together become one 2K/3K/4K/ACE clip.
- **1080p · 60 fps · game audio only.** Recording runs on OBS's engine (libobs) with your GPU's hardware encoder (NVENC, Quick Sync or AMF; x264 as a fallback). Discord and music are not captured.
- **Rounds and matches from the game log.** Match start, round boundaries, the map and the final result come from VALORANT's own `ShooterGame.log`.
- **Quick clip** with `Insert` (the last 30 s), **bookmark** with `Ctrl+Insert`.
- **Optional slow-motion** on each kill.
- **YouTube upload** after every match ("Valorant Highlights 14 Dec 2026 (1)", numbered per day) into a playlist, or one combined video for the whole session.
- **In-game overlay** (Full / Minimal / Off): a REC pill, kill toasts and progress cards. It is excluded from screen capture, so it never shows up in your clips.
- **Matches page** to watch a match with kill and death markers on its timeline, re-trim any clip from the playhead, make a vertical Short, upload, or delete.
- **Looks after the PC.** Starts with Windows, can open VALORANT for you, keeps the PC awake while recording or uploading, can shut down when everything is done (with 60 s to cancel), and frees disk space by removing the oldest full recordings first.

## Install

1. Download or build the `ValorantClipper` folder (see [Build](#build)) and put it anywhere, e.g. `C:\Apps\ValorantClipper`.
2. Run `ValorantClipper.exe`. It adds itself to the tray and to Windows startup.
3. Click the tray icon to open the window. In **Settings → YouTube**, click **Connect** to enable uploads.

Requirements: Windows 10 2004 or later (Windows 11 recommended), 64-bit, any GPU with a hardware H.264 encoder (otherwise the CPU encoder is used).

Data lives in `%APPDATA%\ValorantClipper` (settings, logs, YouTube sign-in). Clips are saved in `Videos\ValorantClipper` by default, one folder per match:

```
2026-12-14 21-03-11/
  match.mp4            full recording (kept for 3 days by default)
  match.json           rounds, kills, deaths, clips, upload state
  clips/01 R2 Kill.mp4
  clips/02 R5 3K.mp4
  highlights.mp4       all clips joined
```

## Using it

| | |
|---|---|
| Play a match | Recording starts when the match loads and stops when it ends. Clips are cut and uploaded right after. |
| `Insert` | Quick clip: saves the last 30 s (length in Settings). |
| `Ctrl+Insert` | Bookmark the current moment. |
| Tray icon | Left-click opens the window; right-click for Quick clip, Open clips folder, Cancel shutdown, Quit. |
| Matches → a match | Click the timeline to jump. Select a clip, move the playhead, then **Start ← playhead** / **End ← playhead** and **Save trim** to re-cut it. |

## Build

Needed on the build machine:

- Rust with the MSVC toolchain (`rustup toolchain install stable-x86_64-pc-windows-msvc`)
- `cargo install cargo-obs-build` (downloads the OBS 32 runtime)
- .NET 10 SDK
- Visual Studio 2022+ Build Tools with "Desktop development with C++"
- In `vendor/` (not in git): `ffmpeg.exe` and, for YouTube, `client_secret.json`. Make the icon
  (`vendor/icon.ico` and `ui/Assets/AppIcon.ico`) with `python tools/make_icon.py` (needs Pillow).

```powershell
python build.py            # build, then swap into dist\ValorantClipper
python build.py --stage    # build into dist\ValorantClipper.new only (safe while playing)
python build.py --swap     # swap a staged build in (VALORANT and the app must be closed)
```

The result is `dist\ValorantClipper\`. Copy the whole folder; the exe needs the DLLs next to it.

### YouTube client secret

Uploads use your own Google Cloud OAuth client so nothing goes through a third party:

1. In the Google Cloud console, create a project and enable **YouTube Data API v3**.
2. Configure the OAuth consent screen (External, add yourself as a test user).
3. Create credentials → **OAuth client ID** → **Desktop app**, download the JSON and save it as `vendor/client_secret.json`.

The app asks for the `youtube` scope (upload videos and manage its playlist). The secret is read at runtime from next to the exe and must never be committed (`vendor/` is git-ignored).

## Development

```powershell
cd core
cargo +stable-x86_64-pc-windows-msvc test                 # detector, planner, log parser, settings
cargo +stable-x86_64-pc-windows-msvc build --release
.\target\release\ValorantClipper.exe --scan "C:\path\to\recording.mp4"   # list the kills the detector finds
.\target\release\ValorantClipper.exe --test-record 10      # record 10 s, report encoder and memory
.\target\release\ValorantClipper.exe --overlay-demo        # show every overlay element for 20 s
```

The window: `cd ui; dotnet run`. See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) for how the pieces fit.

## Credits and license

- Kill detection is adapted from [Segra](https://github.com/Segergren/Segra) (GPL-2.0) by Segergren.
- Recording uses [OBS Studio](https://obsproject.com/)'s libobs through [libobs-rs](https://github.com/libobs-rs/libobs-rs).
- Cutting and joining use [FFmpeg](https://ffmpeg.org/).

Because it includes GPL-2.0 code, Valorant Clipper is licensed under the **GNU GPL v2 or later** ([LICENSE](LICENSE)).

Not affiliated with or endorsed by Riot Games. VALORANT is a trademark of Riot Games, Inc. The app only reads the screen and the game's log file; it never reads or modifies the game's memory or files.

Earlier versions (Python, then Rust v1) are kept on the `legacy-2026-12-14` branch.
