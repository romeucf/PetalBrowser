<p align="center">
  <img src="Petal_logo.png" alt="Petal Browser logo" width="360">
</p>

<h1 align="center">Petal Browser</h1>

<p align="center">A lightweight, native browser for Windows 11.</p>

## What is Petal?

Petal keeps the browser interface small and uses Microsoft Edge WebView2 to render websites. The tab strip, address bar, Home, and Bookmarks are native Windows surfaces. Home and Bookmarks can open without starting a web renderer.

Petal stores browsing data in a local profile. It has no browser account, cloud sync, or built-in telemetry upload.

## Try Alpha 0.1

Download the Windows x64 ZIP from [GitHub Releases](https://github.com/romeucf/PetalBrowser/releases/tag/v0.1.0-alpha.1), extract it, and run `petal-browser.exe`. You will need Windows 11 x64 and the Microsoft Edge WebView2 Evergreen Runtime.

This early preview includes animated tab reordering and opening, local bookmarks, and private tabs. The portable executable is distributed without an Authenticode signature.

| Shortcut | Action |
| --- | --- |
| Ctrl+L | Focus the address bar |
| Ctrl+T | Open a new tab |
| Ctrl+Tab | Switch tabs |
| Ctrl+Shift+N | Open a private tab |

## Build from source

Install the Rust MSVC toolchain, the Windows SDK, and the WebView2 Evergreen Runtime. From the repository root, run the following commands.

```powershell
cargo build --release --locked -p petal-browser
.\target\release\petal-browser.exe
```

See the [project architecture](AGENTS.md) and [Windows packaging guide](docs/RELEASE_PACKAGING.md) for more details.
