# Petal Browser

Petal is a native Windows browser with a Rust control plane, CPU-rendered Win32 chrome, and Microsoft Edge WebView2 Evergreen for web content. The 1.0 candidate targets Windows 11 x64.

## Build and run

Install the Rust MSVC toolchain, Windows SDK, and WebView2 Evergreen Runtime. From the repository root:

    cargo build --release --locked -p petal-browser
    .\target\release\petal-browser.exe

Use Ctrl+L to enter a URL or search, Ctrl+T to open a tab, Ctrl+Tab to switch tabs, and Ctrl+Shift+N to open a private tab. Ctrl+Shift+K toggles keep-active on the current tab. Ctrl+Shift+B toggles Shields when a signed local filter bundle is installed.

See [release readiness](docs/RELEASE_READINESS_V1.0.0.md) for the candidate's status and [Windows packaging](docs/RELEASE_PACKAGING.md) for the release procedure.
