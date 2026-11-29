# Dynamic Windows

A lightweight native Windows 10/11 desktop overlay written in Rust and WebView2, bringing a customizable Dynamic Island and Notch bar to the top of your screen.

## Download

Get the latest release from [GitHub Releases](https://github.com/voiceline-diskrep/dynamic-windows/releases/latest):

- **Installer (.exe)**: [DynamicWindows-Setup-v2.4.1.exe](https://github.com/voiceline-diskrep/dynamic-windows/releases/latest/download/DynamicWindows-Setup-v2.4.1.exe) (self-contained C# setup, no admin rights required)
- **Portable Archive (.zip)**: [DynamicWindows-2.4.1.zip](https://github.com/voiceline-diskrep/dynamic-windows/releases/latest/download/DynamicWindows-2.4.1.zip)

## Screenshots

![Home View](docs/screenshots/home.png)

![Media and Word-Synced Lyrics](docs/screenshots/media.png)

![System Resources and Cleanup](docs/screenshots/resources.jpg)

![New Song Popup](docs/screenshots/song-popup.jpg)

## Features

- **Dynamic Island and Notch Modes**: Smoothly morphs between a floating pill and a top-bezel notch with animated transitions.
- **Hover-to-Hide and Click-to-Expand**: Hover the resting top bar to tuck it cleanly into the top edge; click to expand your workspace.
- **Configurable Tab Bar**: Place the navigation strip on the top, bottom, left, or right edge, reorder tabs, and hide tabs you do not need.
- **Home**: Live rolling digital clock, date, laptop battery ring, latest notification preview, and compact month calendar.
- **Media and Synced Lyrics**: Windows GSMTC media integration with album art, 6-bar equalizer, word-by-word or line-by-line synced lyrics, playback speed/offset controls, and an optional new-song popup card (hover to hide).
- **Notes and To-Do**: Rich-text Notes editor (fonts, headings, checklists, bullet lists) with 5-language voice dictation (`EN`, `ID`, `ZH`, `DE`, `ES`), plus categorized To-Do tasks with instant voice-to-task creation.
- **Clock**: Timer (mouse-wheel dial with tactile sound), Stopwatch, Alarms, and Focus/Pomodoro sessions with resting pill countdowns.
- **Calendar**: Month grid with custom colored events and daily, weekly, monthly, or yearly recurrence.
- **Drop Shelf**: 3-column square file shelf supporting drag-in (One-Time Use vs Keep) and drag-out into any Windows app.
- **Clipboard History**: Tracks your last 25 copied items with search and pin support.
- **AI Monitor**: Tracks active sessions and tool progress for Antigravity, Claude Code, and ChatGPT Codex.
- **Bluetooth Detection**: Shows a top popup with device name and battery percentage when a Bluetooth device connects.
- **System Resources and Cleanup** (optional tab, off by default): Live CPU, RAM, GPU, and Wi-Fi speeds with sparklines, optional Always Show CPU % beside the clock, and opt-in Recycle Bin, Windows Temp, `%TEMP%`, and RAM cleanup.
- **Screen Time** (optional tab, off by default): Tracks today's active app usage with a segmented activity bar and per-app breakdown.
- **Performance and Customization**: Native Rust + WebView2 footprint (~10 MB idle RAM), Smart Game Mode (`Ctrl+Shift+G`), FPS limiter (`30`, `60`, `90`, `144`, `Uncapped`), Lite Mode, Reduced Motion, Liquid Glass edge refraction, tactile physics dials in Settings, and custom system fonts (`Segoe UI Variable Text` default).

## Keyboard Shortcuts

- `Ctrl + Shift + G`: Toggle Game Mode
- `Ctrl + Alt + T`: Untuck Island
- `Ctrl + Alt + H`: Tuck Island

## Build from Source

Requirements: Windows 10/11, Rust (`cargo`), Node.js, and .NET Framework 4 (`csc.exe` for packaging the single-file setup).

```powershell
npm test
cd src-rust
cargo test
cd ..
npm run build:setup
```

The portable archive is written to `dist/DynamicWindows-<version>.zip` and the standalone installer to `installer_output/DynamicWindows-Setup-v<version>.exe`.
