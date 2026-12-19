<h1 align="center">fi-tray</h1>

<p align="center">
  <img src="https://img.shields.io/badge/100%25-Rust-B7410E?style=flat-square&logo=rust&logoColor=white&labelColor=555555" alt="100% Rust">
  <img src="https://img.shields.io/badge/Windows-0078D4?style=flat-square" alt="Windows">
</p>

<p align="center">
  A tiny portable Windows taskbar monitor for CPU, RAM, and network, with a built-in <a href="https://github.com/fimln/no-sleep">No-Sleep</a> toggle.<br />
  100% Rust, <a href="https://knowyourmeme.com/memes/stilgar-dune-character">As written</a>, and just 200 KB.
</p>

<p align="center">
  <strong><a href="https://github.com/fimln/fi-tray/releases/latest/download/fi-tray.exe">Download for Windows x64</a></strong>
</p>

<p align="center">
  <img src="assets/preview.png" alt="fi-tray taskbar preview" width="470">
</p>

## Usage

Run `fi-tray.exe`. Live CPU, RAM, download, and upload metrics appear directly on the Windows taskbar. Hover the tray icon for a quick summary. Right-click either the taskbar readout or the tray icon to toggle the taskbar monitor, enable No-Sleep, switch between Indonesian and English, toggle startup at sign-in, or exit.

Because `fi-tray.exe` is unsigned, Windows SmartScreen may show a warning on first launch (click **More info** then **Run anyway**). If you move `fi-tray.exe` to another folder after enabling startup, toggle the startup option off and on again to update the saved path.

## Build

On Windows with Rust and the MSVC build tools installed, run `cargo build --locked --release`. You'll find `fi-tray.exe` in `target\release`.

## License

[AGPL-3.0-or-later](LICENSE). Taskbar DirectWrite rendering and UI Automation integration are adapted from [Argus](https://github.com/Ray-lea/Argus) (Argus contributors, AGPL-3.0-or-later) and modified for `fi-tray`.
