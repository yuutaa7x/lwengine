# Copy `lwed.exe`, `lwe.exe`, `lwe-gui.exe`, and the app icon into a folder
# together with every MSYS2 DLL they need, so the binaries run without
# `C:\msys64\mingw64\bin` on PATH.
#
# The GNU release builds with `--features video-ffmpeg` by default, so video
# and AVIF decode in-process for the daemon and the GUI without an external
# `ffmpeg.exe`/`ffprobe.exe`. That links ~110 MSYS2 DLLs (FFmpeg plus its
# codec stack). Windows finds them only next to the exe, on PATH, or via the
# loader search path, so a shipped build must carry them.
#
# Usage: powershell -NoProfile -ExecutionPolicy Bypass -File scripts/bundle-dlls.ps1
#   ... -Features @()                      build without in-process FFmpeg
#   ... -Dist dist -MinGW C:\msys64\mingw64\bin
param(
    [string]$Dist = "dist",
    [string]$MinGW = "C:\msys64\mingw64\bin",
    [string[]]$Features = @("video-ffmpeg")
)

$ErrorActionPreference = "Stop"
$root = Split-Path $PSScriptRoot -Parent
$objdump = Join-Path $MinGW "objdump.exe"
if (-not (Test-Path $objdump)) {
    throw "objdump not found at $objdump; install MSYS2 or pass -MinGW"
}

$featureList = @($Features | ForEach-Object { $_ -split ',' } | Where-Object { $_ })
$useVideoFfmpeg = $featureList -contains "video-ffmpeg"
$mingwRoot = Split-Path $MinGW -Parent

# Help cargo, bindgen, pkg-config, and dlltool find the MSYS2 toolchain even
# when the caller did not export the usual variables.
if ($useVideoFfmpeg) {
    if (-not $env:FFMPEG_DIR) { $env:FFMPEG_DIR = $mingwRoot }
    if (-not $env:PKG_CONFIG_PATH) {
        $env:PKG_CONFIG_PATH = Join-Path $mingwRoot "lib\pkgconfig"
    }
    if (-not $env:LIBCLANG_PATH) { $env:LIBCLANG_PATH = $MinGW }
    $pathParts = $env:PATH -split ';'
    if ($pathParts -notcontains $MinGW) {
        $env:PATH = "$MinGW;$env:PATH"
    }
}

Push-Location $root
try {
    if ($useVideoFfmpeg) {
        & cargo build --release -p lwe-daemon --features video-ffmpeg
        if ($LASTEXITCODE -ne 0) { throw "cargo build of lwe-daemon failed" }
        & cargo build --release -p lwe-cli --features video-ffmpeg
        if ($LASTEXITCODE -ne 0) { throw "cargo build of lwe-cli failed" }
        & cargo build --release -p lwe-gui --features video-ffmpeg
        if ($LASTEXITCODE -ne 0) { throw "cargo build of lwe-gui failed" }
    } else {
        & cargo build --release -p lwe-daemon
        if ($LASTEXITCODE -ne 0) { throw "cargo build of lwe-daemon failed" }
        & cargo build --release -p lwe-cli
        if ($LASTEXITCODE -ne 0) { throw "cargo build of lwe-cli failed" }
        & cargo build --release -p lwe-gui
        if ($LASTEXITCODE -ne 0) { throw "cargo build of lwe-gui failed" }
    }
} finally {
    Pop-Location
}

$out = Join-Path $root $Dist
New-Item -ItemType Directory -Force -Path $out | Out-Null
# dist is generated output: drop old DLLs so imports from a previous feature
# set do not leak into the package.
Get-ChildItem $out -File | Remove-Item -Force

# GNU objdump lists the regular import table but not the delay-import table,
# so read delay-import descriptors straight from the PE data directory. The
# FFmpeg DLLs are delay-loaded (crates/lwe-media/build.rs) and still need to be
# bundled next to the exe.
function Get-DelayImports([string]$File) {
    $bytes = [IO.File]::ReadAllBytes((Resolve-Path $File).Path)
    function U16([int]$Offset) { [int][BitConverter]::ToUInt16($bytes, $Offset) }
    function U32([int]$Offset) { [long][BitConverter]::ToUInt32($bytes, $Offset) }
    $pe = [int](U32 0x3c)
    if ($pe -lt 0 -or $pe + 4 -ge $bytes.Length -or $bytes[$pe] -ne 0x50 -or $bytes[$pe + 1] -ne 0x45) {
        return @()
    }
    $coff = $pe + 4
    $sections = U16 ($coff + 2)
    $optionalSize = U16 ($coff + 16)
    $optional = $coff + 20
    $magic = U16 $optional
    if ($magic -eq 0x20b) {
        $dataDirs = $optional + 112
    } elseif ($magic -eq 0x10b) {
        $dataDirs = $optional + 96
    } else {
        return @()
    }
    $delayRva = U32 ($dataDirs + 13 * 8)
    $delaySize = U32 ($dataDirs + 13 * 8 + 4)
    if ($delayRva -eq 0 -or $delaySize -eq 0) { return @() }
    $sectionTable = $optional + $optionalSize
    function RvaToOffset([long]$Rva) {
        for ($i = 0; $i -lt $sections; $i++) {
            $section = $sectionTable + $i * 40
            $virtualSize = U32 ($section + 8)
            $virtualAddress = U32 ($section + 12)
            $rawSize = U32 ($section + 16)
            $rawOffset = U32 ($section + 20)
            $span = [Math]::Max($virtualSize, $rawSize)
            if ($Rva -ge $virtualAddress -and $Rva -lt ($virtualAddress + $span)) {
                return [int]($rawOffset + ($Rva - $virtualAddress))
            }
        }
        return -1
    }
    $names = @()
    $descriptor = RvaToOffset $delayRva
    for ($i = 0; $descriptor -ge 0 -and $i -lt 32; $i++) {
        $entry = $descriptor + $i * 32
        if ($entry + 32 -gt $bytes.Length) { break }
        $nameRva = U32 ($entry + 4)
        if ($nameRva -eq 0) { break }
        $nameOffset = RvaToOffset $nameRva
        if ($nameOffset -lt 0) { continue }
        $end = $nameOffset
        while ($end -lt $bytes.Length -and $bytes[$end] -ne 0) { $end++ }
        $names += [Text.Encoding]::ASCII.GetString($bytes, $nameOffset, $end - $nameOffset)
    }
    return $names
}

# Import table of one PE file: every DLL it loads by name, from both the
# regular import table (objdump) and the delay-import table.
function Get-Imports([string]$File) {
    $lines = & $objdump -p $File 2>$null
    $names = @()
    foreach ($line in $lines) {
        if ($line -match "DLL Name:\s*(\S+)") { $names += $Matches[1] }
    }
    $names += Get-DelayImports $File
    return $names
}

$exes = @("lwed", "lwe", "lwe-gui") | ForEach-Object { Join-Path $root "target\release\$_.exe" }
foreach ($exe in $exes) {
    if (-not (Test-Path $exe)) { throw "missing $exe; build it first" }
    Copy-Item $exe $out -Force
}
Copy-Item (Join-Path $root "assets\lwengine.ico") $out -Force

# Bundle the FFmpeg command-line tools next to the DLLs so the GUI's
# compress & resize feature works in the release build without a system
# ffmpeg installation.
$toolExes = @()
if ($useVideoFfmpeg) {
    foreach ($tool in @("ffmpeg.exe", "ffprobe.exe")) {
        $toolPath = Join-Path $MinGW $tool
        if (Test-Path $toolPath) {
            Copy-Item $toolPath $out -Force
            $toolExes += $toolPath
        } else {
            Write-Warning "$tool not found in $MinGW; compress & resize will need ffmpeg on PATH"
        }
    }
}

# Breadth-first: resolve every import from the MSYS2 bin folder. DLLs that are
# not there are Windows system DLLs and must not be copied.
$seen = @{}
$queue = [System.Collections.Generic.Queue[string]]::new()
foreach ($exe in ($exes + $toolExes)) { $queue.Enqueue($exe) }
$copied = 0
$bundledFfmpeg = $false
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
        if ($dll -like "avcodec-*.dll" -or $dll -ieq "avcodec.dll") {
            $bundledFfmpeg = $true
        }
        $queue.Enqueue($source)
    }
}

if ($useVideoFfmpeg -and -not $bundledFfmpeg) {
    throw "video-ffmpeg was requested but no avcodec DLL import was found in the built binaries"
}

$size = [int]((Get-ChildItem $out | Measure-Object Length -Sum).Sum / 1MB)
"copied $copied DLLs into $out (total $size MB)"
"run: $out\lwed.exe"
