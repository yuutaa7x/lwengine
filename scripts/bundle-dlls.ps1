# Copy `lwed.exe`, `lwe.exe`, `lwe-gui.exe`, and the app icon into a folder
# together with every MSYS2 DLL they need, so the binaries run without
# `C:\msys64\mingw64\bin` on PATH.
#
# The GNU build links FFmpeg with `--features video-ffmpeg`, which imports
# ~110 DLLs (FFmpeg plus its codec stack). Windows finds them only next to the
# exe, on PATH, or via the loader search path, so a shipped build must carry
# them.
#
# Usage: powershell -NoProfile -ExecutionPolicy Bypass -File scripts/bundle-dlls.ps1
param(
    [string]$Dist = "dist",
    [string]$MinGW = "C:\msys64\mingw64\bin",
    [string[]]$Features = @()
)

$ErrorActionPreference = "Stop"
$root = Split-Path $PSScriptRoot -Parent
$objdump = Join-Path $MinGW "objdump.exe"
if (-not (Test-Path $objdump)) {
    throw "objdump not found at $objdump; install MSYS2 or pass -MinGW"
}

$featureArgs = @()
if ($Features.Count -gt 0) { $featureArgs = @("--features", ($Features -join ",")) }

Push-Location $root
try {
    & cargo build --release -p lwe-daemon -p lwe-cli @featureArgs
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed" }
    & cargo build --release -p lwe-gui
    if ($LASTEXITCODE -ne 0) { throw "cargo build of lwe-gui failed" }
} finally {
    Pop-Location
}

$out = Join-Path $root $Dist
New-Item -ItemType Directory -Force -Path $out | Out-Null
# dist is generated output: drop old DLLs so imports from a previous feature
# set do not leak into the package.
Get-ChildItem $out -File | Remove-Item -Force

# Import table of one PE file: every DLL it loads by name.
function Get-Imports([string]$File) {
    $lines = & $objdump -p $File 2>$null
    foreach ($line in $lines) {
        if ($line -match "DLL Name:\s*(\S+)") { $Matches[1] }
    }
}

$exes = @("lwed", "lwe", "lwe-gui") | ForEach-Object { Join-Path $root "target\release\$_.exe" }
foreach ($exe in $exes) {
    if (-not (Test-Path $exe)) { throw "missing $exe; build it first" }
    Copy-Item $exe $out -Force
}
Copy-Item (Join-Path $root "assets\lwengine.ico") $out -Force

# Breadth-first: resolve every import from the MSYS2 bin folder. DLLs that are
# not there are Windows system DLLs and must not be copied.
$seen = @{}
$queue = [System.Collections.Generic.Queue[string]]::new()
foreach ($exe in $exes) { $queue.Enqueue($exe) }
$copied = 0
while ($queue.Count -gt 0) {
    $file = $queue.Dequeue()
    foreach ($dll in Get-Imports $file) {
        $key = $dll.ToLowerInvariant()
        if ($seen.ContainsKey($key)) { continue }
        $seen[$key] = $true
        $source = Join-Path $MinGW $dll
        if (-not (Test-Path $source)) { continue } # system DLL
        Copy-Item $source $out -Force
        $copied += 1
        $queue.Enqueue($source)
    }
}

$size = [int]((Get-ChildItem $out | Measure-Object Length -Sum).Sum / 1MB)
"copied $copied DLLs into $out (total $size MB)"
"run: $out\lwed.exe"
