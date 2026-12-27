param(
    [string]$SourceExe = "target\release\vela-ui.exe",
    [string]$OutDir = "dist\release"
)

$ErrorActionPreference = "Stop"

if (-not (Test-Path -LiteralPath $SourceExe -PathType Leaf)) {
    throw "Release binary not found: $SourceExe"
}

$bytes = [System.IO.File]::ReadAllBytes((Resolve-Path -LiteralPath $SourceExe).Path)
$peOffset = [BitConverter]::ToInt32($bytes, 0x3C)
$subsystem = [BitConverter]::ToUInt16($bytes, $peOffset + 4 + 20 + 68)
if ($bytes.Length -lt 2 -or $bytes[0] -ne 0x4D -or $bytes[1] -ne 0x5A) {
    throw "Source file is missing PE MZ magic header."
}
if ($subsystem -ne 2) {
    throw "Expected Windows GUI PE subsystem (2), got $subsystem."
}

New-Item -ItemType Directory -Path $OutDir -Force | Out-Null
$outExe = Join-Path $OutDir "Vela.exe"
$outSha = Join-Path $OutDir "Vela.exe.sha256"

Copy-Item -LiteralPath $SourceExe -Destination $outExe -Force
$hash = (Get-FileHash -LiteralPath $outExe -Algorithm SHA256).Hash.ToLowerInvariant()
$utf8NoBom = New-Object System.Text.UTF8Encoding($false)
[System.IO.File]::WriteAllText($outSha, "$hash  Vela.exe`n", $utf8NoBom)

$fi = Get-Item -LiteralPath $outExe
Write-Host "PACKAGED_RELEASE_EXE=$outExe SIZE=$($fi.Length) PE_SUBSYSTEM=$subsystem"
Write-Host "PACKAGED_RELEASE_SHA=$outSha SHA256=$hash"
