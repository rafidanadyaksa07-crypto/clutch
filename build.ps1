# Builds Clutch. Extra arguments go to cargo, e.g.:  .\build.ps1 test
$CargoArgs = $args
$ErrorActionPreference = 'Stop'
$env:Path = "$env:USERPROFILE\.cargo\bin;$env:Path"
if (-not $CargoArgs) { $CargoArgs = @('build', '--release') }

Push-Location $PSScriptRoot
try {
    $sysroot = (& rustc --print sysroot).Trim()
    if ($sysroot -like '*windows-gnu') {
        $env:RUST_LLD = "$sysroot\lib\rustlib\x86_64-pc-windows-gnu\bin\rust-lld.exe"
        $bin = "$PSScriptRoot\target\tools"
        if (-not (Test-Path "$bin\dlltool.exe")) {
            New-Item -ItemType Directory -Force $bin | Out-Null
            & rustc -O --edition 2024 "$PSScriptRoot\tools\dlltool.rs" -o "$bin\dlltool.exe"
            if ($LASTEXITCODE) { throw 'Could not build the dlltool stand-in' }
        }
        $env:Path = "$bin;$env:Path"
        # GNU ld crashes programs built from these import libraries; Rust's bundled lld does not.
        $env:CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER = 'rust-lld'
    }
    # cmd merges stderr without PowerShell 5.1 turning progress lines into errors.
    cmd /c "cargo $($CargoArgs -join ' ') 2>&1"
    exit $LASTEXITCODE
} finally { Pop-Location }
