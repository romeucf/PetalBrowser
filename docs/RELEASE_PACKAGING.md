# Package Petal Browser 1.0 for Windows x64

The interactive 1.0 candidate targets Windows 11 x64 and uses the Microsoft Edge WebView2 Evergreen Runtime. The MSI installs under Program Files\Petal Browser. Run the installed executable from that directory. The MSI installs the executable, license, and release notice, and leaves the user's existing profile in Local App Data.

Windows branding comes from Petal_icon.png and Petal_logo.png at the repository root. After changing the originals, regenerate the checked-in Windows resources with scripts/release/prepare_branding.ps1 and pass the Windows SDK rc.exe path as ResourceCompiler.

## Local validation

Build with the Windows MSVC target and use a fresh output directory. The preview uses a published Ed25519 fixture key and is for local validation.

    cargo build --release --locked -p petal-browser
    python scripts/release/package_release.py --self-test
    python scripts/release/build_signed_delta.py --self-test
    python scripts/release/package_release.py --stage-only --test-key --target windows-x64 --output target/preview
    python scripts/release/package_release.py --verify target/preview --test-key --target windows-x64

WiX can build an unsigned engineering MSI from the preview payload for inspection. Windows Installer administrative extraction verifies the embedded payload independently. Installation, upgrade, and uninstall must also be exercised on the final signed MSI. The final package needs a trusted Authenticode certificate and timestamp as well as the signed inventory.

## Signed release candidate

On the Windows signer, pass WiX and the Windows SDK SignTool paths, the production certificate thumbprint in the current user's certificate store, and the independently pinned Ed25519 public key. Supply the matching private Ed25519 seed through a protected key file or the existing release signing environment. Keep the file and seed out of version control and command output.

    python scripts/release/package_release.py --target windows-x64 --wix <wix-path> --signtool <signtool-path> --certificate-thumbprint <thumbprint> --public-key <pinned-key> --key-file <private-seed-file> --output target/signed-1.0.0
    python scripts/release/package_release.py --verify target/signed-1.0.0 --target windows-x64 --public-key <pinned-key>

The packaging script signs and verifies the staged EXE, builds the MSI from it, signs and verifies the MSI, then signs the inventory and writes SHA-256 checksums from those exact files. Verify the EXE and MSI independently with SignTool before local acceptance. The first public release uses a full installer.

See [release readiness](RELEASE_READINESS_V1.0.0.md) for outstanding gates and [Evergreen distribution](https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/distribution) for the runtime prerequisite.
