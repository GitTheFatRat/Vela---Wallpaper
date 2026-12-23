param(
    [string]$OutDir = "dist\vela-portable",
    [string]$ReleaseDir = "target\release",
    [switch]$SingleFile,
    [string]$SingleFileOutDir = "test",
    [string]$SingleFileName = "Vela.exe"
)

$ErrorActionPreference = "Stop"

if ($SingleFile) {
    if (-not (Test-Path -LiteralPath $SingleFileOutDir)) {
        New-Item -ItemType Directory -Path $SingleFileOutDir | Out-Null
    }
    $destExe = Join-Path (Resolve-Path -LiteralPath $SingleFileOutDir).Path $SingleFileName
    $running = Get-Process -ErrorAction SilentlyContinue | Where-Object {
        $_.Path -and ($_.Path -ieq $destExe)
    }
    if ($running) {
        throw "Refusing to overwrite running executable: $destExe (PID: $($running.Id -join ', '))"
    }
    cargo build --release -p vela-ui --features single-file-portable
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build failed with exit code $LASTEXITCODE"
    }
    $builtExe = Join-Path $ReleaseDir "vela-ui.exe"
    if (-not (Test-Path -LiteralPath $builtExe)) {
        throw "Missing $builtExe after build."
    }
    Copy-Item -LiteralPath $builtExe -Destination $destExe -Force
    Write-Host "Single-file portable binary updated at $destExe (existing data preserved)."
    exit 0
}

$engineExe = Join-Path $ReleaseDir "vela-engine.exe"
$uiExe = Join-Path $ReleaseDir "vela-ui.exe"

if (-not (Test-Path -LiteralPath $engineExe)) {
    throw "Missing $engineExe. Run 'cargo build --release --workspace' first."
}
if (-not (Test-Path -LiteralPath $uiExe)) {
    throw "Missing $uiExe. Run 'cargo build --release --workspace' first."
}

if (Test-Path -LiteralPath $OutDir) {
    Remove-Item -LiteralPath $OutDir -Recurse -Force
}
New-Item -ItemType Directory -Path $OutDir | Out-Null

Copy-Item -LiteralPath $engineExe -Destination (Join-Path $OutDir "vela-engine.exe")
Copy-Item -LiteralPath $uiExe -Destination (Join-Path $OutDir "vela-ui.exe")
Copy-Item -LiteralPath "README.md" -Destination (Join-Path $OutDir "README.md")
Copy-Item -LiteralPath "locales" -Destination (Join-Path $OutDir "locales") -Recurse
Set-Content -LiteralPath (Join-Path $OutDir "portable.flag") -Value "" -NoNewline

# Guard against accidentally packaging personal configs, playlists, backups, caches, addons, or temp artifacts.
$forbiddenNames = @(
    "config.toml",
    "library.json",
    "playlists.json",
    "original_wallpaper.txt",
    "crash_state.json",
    "crash_guard.json"
)
$forbiddenExts = @(".tmp", ".bak", ".vela")
$forbiddenDirs = @("logs", "cache", "library", "tools", "addons")

$forbiddenItems = Get-ChildItem -LiteralPath $OutDir -Recurse -Force | Where-Object {
    if ($_.PSIsContainer) {
        ($_.Name -in $forbiddenDirs) -or ($_.Extension -in $forbiddenExts)
    } else {
        ($_.Name -in $forbiddenNames) -or ($_.Extension -in $forbiddenExts)
    }
}
if ($forbiddenItems) {
    throw "Refusing to ship personal/temp files: $($forbiddenItems.FullName -join ', ')"
}

Write-Host "Portable package created at $OutDir"
