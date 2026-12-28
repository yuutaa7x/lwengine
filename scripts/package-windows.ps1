# Build the Windows release artifacts (FR-7.1):
#   * portable ZIP in target\package\
#   * per-user installer EXE from packaging\windows\lwengine.iss (needs Inno Setup 6)
#
# Usage:
#   powershell -NoProfile -ExecutionPolicy Bypass -File scripts/package-windows.ps1
#   ... -SkipBundle        reuse the existing dist\ folder
#   ... -SkipInstaller     build only the portable ZIP
#   ... -Version 0.1.0     override the version read from Cargo.toml
#   ... -Features @()      build without the in-process FFmpeg decoder
#
# By default the release is built with `--features video-ffmpeg` and bundles
# the MSYS2 FFmpeg DLLs, so users do not need an external ffmpeg install.
param(
    [string]$Version = "",
    [switch]$SkipBundle,
    [switch]$SkipInstaller,
    [string]$MinGW = "C:\msys64\mingw64\bin",
    [string[]]$Features = @("video-ffmpeg"),
    [string]$SignCertPath = $env:LWE_SIGN_CERT,
    [string]$SignPassword = $env:LWE_SIGN_PASSWORD,
    [string]$SignThumbprint = $env:LWE_SIGN_THUMBPRINT,
    [string]$TimestampUrl = "http://timestamp.digicert.com"
)

function Invoke-CodeSign {
    param([string[]]$Paths)
    if (-not $SignCertPath -and -not $SignThumbprint) { return }
    $signtool = Get-Command signtool -ErrorAction SilentlyContinue
    if (-not $signtool) {
        Write-Warning "signtool.exe not found; skipping Authenticode signing."
        return
    }
    foreach ($path in $Paths) {
        if (-not (Test-Path $path)) { continue }
        $args = @("sign", "/fd", "SHA256", "/tr", $TimestampUrl, "/td", "SHA256")
        if ($SignCertPath) {
            $args += @("/f", $SignCertPath)
            if ($SignPassword) { $args += @("/p", $SignPassword) }
        } else {
            $args += @("/sha1", $SignThumbprint)
        }
        $args += $path
        & $signtool.Source @args
        if ($LASTEXITCODE -ne 0) { throw "signtool failed for $path with exit code $LASTEXITCODE" }
        "signed: $path"
    }
}

$ErrorActionPreference = "Stop"
$root = Split-Path $PSScriptRoot -Parent
$packageDir = Join-Path $root "target\package"
$dist = Join-Path $root "dist"
$featureList = @($Features | ForEach-Object { $_ -split ',' } | Where-Object { $_ })

if (-not $Version -and $env:LWE_VERSION) {
    $Version = $env:LWE_VERSION
}
if (-not $Version) {
    $cargo = Get-Content (Join-Path $root "Cargo.toml") -Raw
    if ($cargo -match '(?m)^version\s*=\s*"([^"]+)"') {
        $Version = $Matches[1]
    } else {
        throw "could not read the workspace version from Cargo.toml; pass -Version"
    }
}

if (-not $SkipBundle) {
    & powershell -NoProfile -ExecutionPolicy Bypass -File (Join-Path $PSScriptRoot "bundle-dlls.ps1") -Dist "dist" -MinGW $MinGW -Features ($featureList -join ",")
    if ($LASTEXITCODE -ne 0) { throw "bundle-dlls.ps1 failed" }
}

foreach ($exe in @("lwed.exe", "lwe.exe", "lwe-gui.exe")) {
    if (-not (Test-Path (Join-Path $dist $exe))) {
        throw "missing dist\$exe; run scripts\bundle-dlls.ps1 first"
    }
}

New-Item -ItemType Directory -Force -Path $packageDir | Out-Null

Invoke-CodeSign -Paths @("lwed.exe", "lwe.exe", "lwe-gui.exe" | ForEach-Object { Join-Path $dist $_ })

# Portable ZIP: lwed.exe, lwe.exe, their DLLs, plus a short README.
$portableName = "LWEngine-$Version-windows-x64-portable.zip"
$portablePath = Join-Path $packageDir $portableName
$staging = Join-Path $packageDir "portable"
if (Test-Path $staging) { Remove-Item -Recurse -Force $staging }
New-Item -ItemType Directory -Force -Path $staging | Out-Null
Copy-Item (Join-Path $dist "*") $staging -Recurse -Force
$readme = @"
LWEngine $Version (Windows x64, portable)

Run lwe-gui.exe to open the settings window; it starts lwed.exe automatically.
The CLI lwe.exe controls the running daemon:
  lwe status
  lwe set image:C:\path\to\wallpaper.png --all
  lwe config show
  lwe doctor

Video and AVIF decoding (including GUI thumbnails) run in-process through the
bundled FFmpeg DLLs. The bundled ffmpeg.exe/ffprobe.exe power the Library
compress & resize feature. No external FFmpeg installation is needed; keep the
DLLs and tools next to the exe files.

The GUI application lwe-gui.exe provides a native Rust interface for managing wallpaper settings:
  - Library tab: folder picker, thumbnail grid (PNG/JPEG/WebP/video/AVIF), duplicate video section, compress & resize to monitor, apply or delete files
  - Monitors tab: per-monitor assignment
  - Power & Media tab: edit power rules, media settings, and opt-in update checks
  - Status tab: live daemon diagnostics
  - Drag-and-drop files or folders onto the window
  - Tray icon with Show window, Pause/Resume, Open config, Open config folder, Exit

No installer and no admin rights are needed. To start automatically at login:
  lwe autostart on
"@
Set-Content -Path (Join-Path $staging "README.txt") -Value $readme -Encoding ASCII
Copy-Item (Join-Path $root "CHANGELOG.md") (Join-Path $staging "CHANGELOG.md") -Force
if (Test-Path $portablePath) { Remove-Item -Force $portablePath }
Compress-Archive -Path (Join-Path $staging "*") -DestinationPath $portablePath -CompressionLevel Optimal
Remove-Item -Recurse -Force $staging
"portable ZIP: $portablePath"

if ($SkipInstaller) { exit 0 }

$iscc = Get-Command iscc -ErrorAction SilentlyContinue
if (-not $iscc) {
    foreach ($candidate in @(
        "C:\Program Files (x86)\Inno Setup 6\ISCC.exe",
        "C:\Program Files\Inno Setup 6\ISCC.exe",
        "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe"
    )) {
        if (Test-Path $candidate) { $iscc = $candidate; break }
    }
}
if (-not $iscc) {
    Write-Warning "Inno Setup 6 (ISCC.exe) not found; skipping the installer EXE."
    Write-Warning "Install it from https://jrsoftware.org/isdl.php and rerun with -SkipBundle -SkipInstaller:`$false."
    exit 0
}

$iss = Join-Path $root "packaging\windows\lwengine.iss"
& $iscc "/DAppVersion=$Version" $iss
if ($LASTEXITCODE -ne 0) { throw "ISCC failed with exit code $LASTEXITCODE" }
$installerPath = Join-Path $packageDir "LWEngine-$Version-windows-x64-setup.exe"
Invoke-CodeSign -Paths @($installerPath)
"installer EXE: $installerPath"

# Beta channel: publish SHA-256 hashes next to the artifacts so users can
# verify the download (FR-7.1, beta channel).
$artifacts = @($portablePath, $installerPath) | Where-Object { Test-Path $_ }
$lines = foreach ($artifact in $artifacts) {
    $hash = (Get-FileHash -Algorithm SHA256 -Path $artifact).Hash.ToLowerInvariant()
    "$hash  $(Split-Path $artifact -Leaf)"
}
$sumsPath = Join-Path $packageDir "SHA256SUMS.txt"
Set-Content -Path $sumsPath -Value $lines -Encoding ASCII
"checksums: $sumsPath"
