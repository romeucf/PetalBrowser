param(
    [ValidateSet('classic', 'fast')]
    [string]$Interpreter = 'fast',
    [string]$AotCompiler
)

$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
$crate = Split-Path -Parent $PSScriptRoot
$source = Join-Path $crate 'target/wamr-2.4.6'
$revision = '0fa421193212b3fb45c7f59ec53662cc2851fcc7'

if (!(Test-Path -LiteralPath $source)) {
    git init $source
}
if (!(Test-Path -LiteralPath (Join-Path $source 'build-scripts/runtime_lib.cmake')) -or (git -C $source rev-parse HEAD) -ne $revision) {
    git -C $source fetch --depth 1 https://github.com/bytecodealliance/wasm-micro-runtime.git $revision
    git -C $source checkout --detach FETCH_HEAD
}

$previousSource = $env:PETAL_WAMR_SOURCE
$previousInterpreter = $env:PETAL_WAMR_INTERPRETER
$previousWasm = $env:PETAL_BUNDLED_WASM
$previousAot = $env:PETAL_BUNDLED_AOT
if ($AotCompiler) {
    $AotCompiler = (Resolve-Path -LiteralPath $AotCompiler).Path
}
Push-Location -LiteralPath $crate
try {
    $env:PETAL_WAMR_SOURCE = $source
    $env:PETAL_WAMR_INTERPRETER = $Interpreter
    if ($AotCompiler) {
        $env:PETAL_BUNDLED_WASM = Join-Path $crate 'target/aot-smoke.wasm'
        $env:PETAL_BUNDLED_AOT = Join-Path $crate 'target/aot-smoke.aot'
        # (module (memory 1 3) (func (export "smoke") (result i32) i32.const 42))
        [IO.File]::WriteAllBytes($env:PETAL_BUNDLED_WASM, [byte[]]@(
            0, 97, 115, 109, 1, 0, 0, 0,
            1, 5, 1, 96, 0, 1, 127,
            3, 2, 1, 0,
            5, 4, 1, 1, 1, 3,
            7, 9, 1, 5, 115, 109, 111, 107, 101, 0, 0,
            10, 6, 1, 4, 0, 65, 42, 11
        ))
        $formatFlags = @('--bounds-checks=1', '--stack-bounds-checks=1', '--disable-simd', '--disable-ref-types')
        if ($IsWindows) { $formatFlags += '--target-abi=msvc' }
        & $AotCompiler @formatFlags -o $env:PETAL_BUNDLED_AOT $env:PETAL_BUNDLED_WASM
    }
    cargo test --locked -p petal-wasm --features wamr-native -- --nocapture
    cargo clippy --locked -p petal-wasm --features wamr-native --all-targets -- -D warnings
} finally {
    Pop-Location
    $env:PETAL_WAMR_SOURCE = $previousSource
    $env:PETAL_WAMR_INTERPRETER = $previousInterpreter
    $env:PETAL_BUNDLED_WASM = $previousWasm
    $env:PETAL_BUNDLED_AOT = $previousAot
}
