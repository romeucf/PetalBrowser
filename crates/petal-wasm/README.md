# Petal Tier 1 Wasm

Run the standalone crate from `crates/petal-wasm`.

```powershell
cargo test -p petal-wasm -- --nocapture
cargo clippy -p petal-wasm --all-targets -- -D warnings
cargo bench -p petal-wasm --bench userscript_matcher
```

The default build runs the same pure-Rust bytecode and memory checks as the
native build. The per-module linear-memory default is 8 MiB (128 Wasm pages).
Modules with linear memory must declare a maximum within the supplied budget.
The guard validates module bodies and accepts at most one 32-bit, unshared memory.
It rejects imports, start sections, and WAMR's implicit instantiation exports.

The matcher takes parsed document URLs and treats `@match` and `@exclude` as
Chrome match patterns for HTTP, HTTPS, FTP, and file URLs. Exclusions take
precedence. Select click-to-run in user settings before accepting
`<all_urls>`. Each execution in that mode also requires an activeTab grant for
the target document. [Chromium URLPattern implementation](https://github.com/chromium/chromium/blob/main/extensions/common/url_pattern.cc)

## Native CI entry point

Use PowerShell 7, CMake, a platform C/C++ toolchain, and libclang for bindgen.
On Windows use an MSVC toolchain and set `LIBCLANG_PATH` if bindgen cannot find
libclang. The script fetches the pinned WAMR source under the local Cargo build
directory. Run each interpreter in its own CI matrix job.

```powershell
pwsh -File native/test-native.ps1 -Interpreter fast
pwsh -File native/test-native.ps1 -Interpreter classic
```

`wamr-native` uses the upstream Rust SDK and a crate-local build of its
`wamr-sys` dependency. The CMake build enables the interpreter and AOT loader
and disables both JITs and WASI. libclang is used only to generate the SDK
bindings. [Upstream SDK build script](https://github.com/wasm-micro-runtime/wamr-rust-sdk/blob/4c811b1d90b32b320919ce9afc632a4178175830/crates/wamr-sys/build.rs)

Supply `-AotCompiler <path>` to either script invocation to compile and exercise
a target-specific smoke fixture using the matching WAMR 2.4.6 release tool.
The release provides a SHA-256 digest for each compiler archive.
[WAMR 2.4.6 release assets](https://github.com/wasm-micro-runtime/wasm-micro-runtime/releases/expanded_assets/WAMR-2.4.6)

## Prompt 4.2 handoff

- Add this crate to the Petal workspace and route the native script into CI.
  Move the SDK dependency patch to the workspace manifest at integration time.
- Keep the manager and runtime on their owning thread. Update the enabled count
  from the authorized registry and pass only the selected plugin's bytes to
  instantiation. The last disable drops the WAMR runtime.
- Derive `ActiveTabGranted` from the browser's grant for the current document
  and revoke it when that document loses authorization. Apply the browser's
  injection restrictions, including file access, before evaluating scope.
- The manager currently validates and smoke-instantiates modules. Add an
  execution entry point and resource metering before dispatching guest exports.
  If introducing host imports, keep memory import enforcement at the
  pre-instantiation boundary.
- To bundle an AOT artifact, set `PETAL_BUNDLED_WASM` and `PETAL_BUNDLED_AOT`
  to outputs from the same trusted build. Generate the AOT from that exact Wasm
  with target-matched WAMR and software memory and stack bounds checks. Only a
  byte-identical, validated Wasm input can select the embedded AOT image.
