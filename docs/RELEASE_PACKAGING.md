# Petal release packaging

The v1.0.0 workflow stages a **bootstrap candidate**. The executable runs the command-line zero-renderer startup session. The three installable layouts contain the executable, MIT license and release notice, plus the platform metadata needed for installation.

| Target | Native package | Installed location | Definition |
| --- | --- | --- | --- |
| Windows x64 | MSI | `Program Files/Petal Browser Bootstrap` | `packaging/windows/petal-browser.wxs` |
| Linux x64 | DEB | `/usr/bin/petal-browser` with notices under `/usr/share/doc/petal-browser` | `packaging/linux/control.in` |
| macOS arm64 | PKG | `/Applications/Petal Browser Bootstrap.app` | `packaging/macos/Info.plist.in` |

The stage audit enforces a closed file layout. The WiX definition is limited to file installation under Program Files. The DEB contains one control file and the PKG uses foreground application metadata. Background startup agents, crash-telemetry daemons, the translation utility and Bergamot model files are excluded from all three layouts.

## Local Windows 11 preflight

The preview needs Python 3.11 or newer, Rust and a locally built release executable. WiX, Debian and Apple packaging tools are only used when creating native installers. Commands run from the repository root.

```powershell
cargo build --release -p petal-browser
.\target\release\petal-browser.exe --version
python scripts/release/package_release.py --self-test
python scripts/release/package_release.py --dry-run --test-key --target windows-x64
python scripts/release/package_release.py --stage-only --test-key --target windows-x64 --output target/v1.0.0-preview
python scripts/release/package_release.py --verify target/v1.0.0-preview --test-key --target windows-x64
```

`--dry-run` signs and checks a temporary stage. `--stage-only` leaves a verified directory containing `payload/`, `*.release.json`, `*.sig` and `*.sha256`. It requires a new output directory. Either mode prints the executable's exact byte count and SHA-256. The optional `--signer` flag accepts a previously built `release_signer` executable. Cross-target staging accepts a matching local executable via `--binary`, including when staging on Windows. The self-test exercises all three layouts with synthetic executable headers and rejects tampered payloads, altered signatures, and startup service declarations.

The preview uses a published Ed25519 test vector. Artifact metadata identifies test signatures, and the native build command requires a separately pinned release public key. The signer uses the Petal core library. The manifest signature covers the inventory as written, including the payload and native installer SHA-256 values. Verification checks the detached signature with a public key supplied independently of the bundle. [RFC 8032 test vectors](https://www.rfc-editor.org/rfc/rfc8032#section-7.1)

## Signed deltas

```powershell
python scripts/release/build_signed_delta.py --self-test
python scripts/release/build_signed_delta.py --dry-run --test-key --base path/to/prior.exe --target target/release/petal-browser.exe --version 1.0.0
python scripts/release/build_signed_delta.py --stage-only --test-key --base path/to/prior.exe --target target/release/petal-browser.exe --version 1.0.0 --output target/v1.0.0-delta
python scripts/release/build_signed_delta.py --verify target/v1.0.0-delta --test-key --base path/to/prior.exe
```

The delta tool writes `update.ptdp` and `update.json`. The manifest uses the runtime updater's canonical signing format. Verification reconstructs the target in memory from the supplied base, checks the signature and SHA-256 hashes, and confirms the expected length. To publish a production delta, supply a trusted prior binary, an independently pinned `--public-key`, and `--key-file` containing a raw 32-byte seed or its hexadecimal form. The first bootstrap candidate uses full installers.

## Prepare a signed draft

Set the environment secret `PETAL_RELEASE_SIGNING_SEED` in the GitHub `release` environment to the production seed as 64 hexadecimal digits. Set the repository variable `PETAL_RELEASE_PUBLIC_KEY` to its independently verified 64-digit public key. The seed is passed to the signer through stdin, and packaging tools receive no signing seed. [GitHub Actions secrets](https://docs.github.com/en/actions/how-tos/write-workflows/choose-what-workflows-do/use-secrets)

The tagged workflow builds each artifact on its native platform, using WiX on Windows, `dpkg-deb` on Linux and `pkgbuild` on macOS. Each package is covered by a detached Ed25519 inventory. The draft job verifies the downloaded installers against the pinned release key before attaching them to GitHub. Platform signing and macOS notarization are separate distribution steps. [WiX build options](https://docs.firegiant.com/wix/tools/preprocessor/) · [Debian package tooling](https://manpages.debian.org/bookworm/dpkg/dpkg-deb.1.en.html) · [Apple notarization](https://developer.apple.com/documentation/security/notarizing-macos-software-before-distribution)

After committing the verified source, create the annotated tag and push it to start the draft workflow.

```powershell
git tag -a v1.0.0 -m "Petal Browser Bootstrap v1.0.0"
git push origin refs/tags/v1.0.0
```

Review the draft and its native install and uninstall results before making it public. [GitHub draft releases](https://cli.github.com/manual/gh_release_create)
