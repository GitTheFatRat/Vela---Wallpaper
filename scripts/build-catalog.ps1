param(
    [string]$Repo = "GitTheFatRat/video",

    [string]$Tag = "catalog-v1",

    [Parameter(Mandatory = $true)]
    [string]$InputDir,

    [string]$OutFile = "catalog.json",

    [ValidateSet("release", "raw-main")]
    [string]$PreviewSource = "release",

    [string]$FfmpegPath = "",

    [string]$FfprobePath = ""
)

$ErrorActionPreference = "Stop"

$cleanRepo = $Repo.Trim()
if ($cleanRepo -notmatch '^[A-Za-z0-9._-]+/[A-Za-z0-9._-]+$' -or $cleanRepo -match '\.\.') {
    throw "Invalid -Repo '$Repo': expected 'owner/repo'."
}
$cleanTag = $Tag.Trim()
if ([string]::IsNullOrWhiteSpace($cleanTag) -or $cleanTag -match '[\\/\s:?#]') {
    throw "Invalid -Tag '$Tag': tag must not be empty or contain slashes, spaces, or URL delimiters."
}
if (-not (Test-Path -LiteralPath $InputDir -PathType Container)) {
    throw "Input directory not found: $InputDir"
}

$repoRoot = if ($PSScriptRoot) { Split-Path -Parent $PSScriptRoot } else { (Get-Location).Path }

$reservedNames = @(
    "CON","PRN","AUX","NUL",
    "COM1","COM2","COM3","COM4","COM5","COM6","COM7","COM8","COM9",
    "LPT1","LPT2","LPT3","LPT4","LPT5","LPT6","LPT7","LPT8","LPT9"
)

function ConvertTo-SafeCatalogId([string]$stem) {
    $id = ($stem.ToLowerInvariant() -replace '[^a-z0-9_-]+', '-').Trim('-', '_')
    if ([string]::IsNullOrEmpty($id)) { $id = "wallpaper" }
    if ($id.Length -gt 64) { $id = $id.Substring(0, 64).TrimEnd('-', '_') }
    if ($reservedNames -contains $id.ToUpperInvariant()) { $id = "item-$id" }
    return $id
}

function Find-MediaTool([string]$explicitPath, [string]$exeName) {
    if (-not [string]::IsNullOrWhiteSpace($explicitPath)) {
        if (Test-Path -LiteralPath $explicitPath -PathType Leaf) { return (Resolve-Path -LiteralPath $explicitPath).Path }
        throw "Specified tool not found: $explicitPath"
    }
    $cmd = Get-Command $exeName -ErrorAction SilentlyContinue
    if ($cmd) { return $cmd.Source }
    foreach ($rel in @("tools\ffmpeg\bin\$exeName", "dist\tools\ffmpeg\bin\$exeName")) {
        $cand = Join-Path $repoRoot $rel
        if (Test-Path -LiteralPath $cand -PathType Leaf) { return $cand }
    }
    return $null
}

function Detect-WebpAnimEncoder([string]$ffmpegExe) {
    if (-not $ffmpegExe) { return $null }
    try {
        $psi = New-Object System.Diagnostics.ProcessStartInfo
        $psi.FileName = $ffmpegExe
        $psi.Arguments = "-hide_banner -encoders"
        $psi.UseShellExecute = $false
        $psi.RedirectStandardOutput = $true
        $psi.RedirectStandardError = $true
        $psi.CreateNoWindow = $true
        $proc = [System.Diagnostics.Process]::Start($psi)
        $out = $proc.StandardOutput.ReadToEnd()
        $null = $proc.WaitForExit(10000)
        if ($out -match '\blibwebp_anim\b') { return "libwebp_anim" }
        if ($out -match '\blibwebp\b') { return "libwebp" }
        if ($out -match '\bgif\b') { return "gif" }
    } catch {}
    return $null
}

function Parse-RationalFps([string]$raw) {
    if ([string]::IsNullOrWhiteSpace($raw)) { return $null }
    if ($raw -match '^(\d+(?:\.\d+)?)/(\d+(?:\.\d+)?)$') {
        $num = [double]$Matches[1]
        $den = [double]$Matches[2]
        if ($den -gt 0 -and $num -gt 0) {
            $val = $num / $den
            if ($val -ge 1.0 -and $val -le 240.0) {
                return [int][Math]::Round($val)
            }
        }
    }
    return $null
}

function Read-VideoMeta([string]$ffprobeExe, [string]$videoPath) {
    $meta = @{
        resolution = ""
        fps = 60
        duration_sec = 0.0
        has_audio = $false
    }
    if (-not $ffprobeExe) { return $meta }
    try {
        $psi = New-Object System.Diagnostics.ProcessStartInfo
        $psi.FileName = $ffprobeExe
        $psi.Arguments = "-v error -show_entries stream=codec_type,width,height,avg_frame_rate,r_frame_rate -show_entries format=duration -of json `"$videoPath`""
        $psi.UseShellExecute = $false
        $psi.RedirectStandardOutput = $true
        $psi.RedirectStandardError = $true
        $psi.CreateNoWindow = $true
        $proc = [System.Diagnostics.Process]::Start($psi)
        $raw = $proc.StandardOutput.ReadToEnd()
        $null = $proc.WaitForExit(5000)
        if ($proc.ExitCode -ne 0 -or [string]::IsNullOrWhiteSpace($raw)) { return $meta }
        $parsed = $raw | ConvertFrom-Json
        foreach ($st in @($parsed.streams)) {
            if ($st.codec_type -eq "video" -and $meta.resolution -eq "") {
                if ($st.width -and $st.height) {
                    $meta.resolution = "$($st.width)x$($st.height)"
                }
                $fpsVal = Parse-RationalFps ([string]$st.avg_frame_rate)
                if ($null -eq $fpsVal) {
                    $fpsVal = Parse-RationalFps ([string]$st.r_frame_rate)
                }
                if ($null -ne $fpsVal) {
                    $meta.fps = $fpsVal
                }
            } elseif ($st.codec_type -eq "audio") {
                $meta.has_audio = $true
            }
        }
        if ($parsed.format -and $parsed.format.duration) {
            $dur = 0.0
            if ([double]::TryParse([string]$parsed.format.duration, [System.Globalization.NumberStyles]::Float, [System.Globalization.CultureInfo]::InvariantCulture, [ref]$dur)) {
                if ($dur -ge 0) { $meta.duration_sec = [Math]::Round($dur, 2) }
            }
        }
    } catch {}
    return $meta
}

function Find-PreviewFile([string]$dir, [string]$stem) {
    foreach ($ext in @(".jpg", ".jpeg", ".png", ".webp", ".gif")) {
        $cand = Join-Path $dir "$stem$ext"
        if (Test-Path -LiteralPath $cand -PathType Leaf) { return Get-Item -LiteralPath $cand }
    }
    return $null
}

function Find-PreviewVideoFile([string]$dir, [string]$stem) {
    foreach ($ext in @(".preview.webp", ".preview.gif")) {
        $cand = Join-Path $dir "$stem$ext"
        if (Test-Path -LiteralPath $cand -PathType Leaf) { return Get-Item -LiteralPath $cand }
    }
    return $null
}

function Invoke-ExtractPreview([string]$ffmpegExe, [string]$videoPath, [string]$outJpg, [double]$durationSec) {
    $maxPreviewBytes = 2 * 1024 * 1024
    $seekSec = if ($durationSec -ge 1.2) {
        [Math]::Round([Math]::Min(5.0, [Math]::Max(1.0, $durationSec * 0.15)), 2)
    } else { 0.0 }
    $seekCandidates = if ($seekSec -gt 0.0) { @($seekSec, 0.0) } else { @(0.0) }
    foreach ($ss in $seekCandidates) {
        $ssArg = $ss.ToString([System.Globalization.CultureInfo]::InvariantCulture)
        $psi = New-Object System.Diagnostics.ProcessStartInfo
        $psi.FileName = $ffmpegExe
        $psi.Arguments = "-nostdin -v error -y -ss $ssArg -i `"$videoPath`" -frames:v 1 -update 1 -vf `"scale=min(640\,iw):-2`" -q:v 4 `"$outJpg`""
        $psi.UseShellExecute = $false
        $psi.RedirectStandardOutput = $true
        $psi.RedirectStandardError = $true
        $psi.CreateNoWindow = $true
        $proc = [System.Diagnostics.Process]::Start($psi)
        $null = $proc.StandardError.ReadToEnd()
        $null = $proc.WaitForExit(15000)
        if ($proc.ExitCode -eq 0 -and (Test-Path -LiteralPath $outJpg -PathType Leaf)) {
            $fi = Get-Item -LiteralPath $outJpg
            if ($fi.Length -gt 0 -and $fi.Length -le $maxPreviewBytes) { return $fi }
            Remove-Item -LiteralPath $outJpg -Force -ErrorAction SilentlyContinue
        }
    }
    return $null
}

function Invoke-ExtractAnimatedPreview([string]$ffmpegExe, [string]$encoder, [string]$videoPath, [string]$dir, [string]$stem, [double]$durationSec) {
    if (-not $ffmpegExe -or -not $encoder) { return $null }
    $maxBytes = 16 * 1024 * 1024
    $softTargetBytes = 4 * 1024 * 1024
    $seekSec = if ($durationSec -ge 5.0) {
        [Math]::Round([Math]::Min(5.0, [Math]::Max(1.0, $durationSec * 0.15)), 2)
    } else { 0.0 }
    $ssArg = $seekSec.ToString([System.Globalization.CultureInfo]::InvariantCulture)
    $isWebp = ($encoder -eq "libwebp_anim" -or $encoder -eq "libwebp")
    $outPath = Join-Path $dir $(if ($isWebp) { "$stem.preview.webp" } else { "$stem.preview.gif" })

    $profiles = if ($isWebp) {
        @(
            @{ fps = 15; width = 480; quality = 60 },
            @{ fps = 12; width = 400; quality = 42 }
        )
    } else {
        @(
            @{ fps = 12; width = 480; quality = 0 },
            @{ fps = 10; width = 360; quality = 0 }
        )
    }

    foreach ($prof in $profiles) {
        $psi = New-Object System.Diagnostics.ProcessStartInfo
        $psi.FileName = $ffmpegExe
        if ($isWebp) {
            $psi.Arguments = "-nostdin -v error -y -ss $ssArg -t 4 -i `"$videoPath`" -an -vf `"fps=$($prof.fps),scale=min($($prof.width)\,iw):-2:flags=lanczos`" -c:v $encoder -loop 0 -quality $($prof.quality) -compression_level 4 `"$outPath`""
        } else {
            $psi.Arguments = "-nostdin -v error -y -ss $ssArg -t 4 -i `"$videoPath`" -an -vf `"fps=$($prof.fps),scale=min($($prof.width)\,iw):-2:flags=lanczos,split[s0][s1];[s0]palettegen[p];[s1][p]paletteuse`" -loop 0 `"$outPath`""
        }
        $psi.UseShellExecute = $false
        $psi.RedirectStandardOutput = $true
        $psi.RedirectStandardError = $true
        $psi.CreateNoWindow = $true
        $proc = [System.Diagnostics.Process]::Start($psi)
        $null = $proc.StandardError.ReadToEnd()
        $null = $proc.WaitForExit(120000)
        if ($proc.ExitCode -eq 0 -and (Test-Path -LiteralPath $outPath -PathType Leaf)) {
            $fi = Get-Item -LiteralPath $outPath
            if ($fi.Length -gt 0 -and $fi.Length -le $softTargetBytes) { return $fi }
            if ($fi.Length -gt $softTargetBytes -and $fi.Length -le $maxBytes -and $prof -eq $profiles[-1]) { return $fi }
            Remove-Item -LiteralPath $outPath -Force -ErrorAction SilentlyContinue
        }
    }
    return $null
}

$ffmpeg = Find-MediaTool $FfmpegPath "ffmpeg.exe"
$ffprobe = Find-MediaTool $FfprobePath "ffprobe.exe"
$animEncoder = Detect-WebpAnimEncoder $ffmpeg
$releaseBaseUrl = "https://github.com/$cleanRepo/releases/download/$cleanTag"
$previewBaseUrl = if ($PreviewSource -eq "raw-main") {
    "https://raw.githubusercontent.com/$cleanRepo/main/previews"
} else {
    $releaseBaseUrl
}

$videos = @(Get-ChildItem -LiteralPath $InputDir -File -Filter "*.mp4" | Sort-Object Name)
$items = New-Object System.Collections.Generic.List[object]
$uploadFiles = New-Object System.Collections.Generic.List[string]
$usedIds = @{}
$generatedPreviews = 0
$generatedAnimPreviews = 0

foreach ($video in $videos) {
    $stem = [System.IO.Path]::GetFileNameWithoutExtension($video.Name)
    $id = ConvertTo-SafeCatalogId $stem
    $suffix = 2
    while ($usedIds.ContainsKey($id)) {
        $id = ConvertTo-SafeCatalogId "$stem-$suffix"
        $suffix++
    }
    $usedIds[$id] = $true

    $hash = (Get-FileHash -LiteralPath $video.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
    $meta = Read-VideoMeta $ffprobe $video.FullName
    $previewFile = Find-PreviewFile $InputDir $stem
    if (-not $previewFile -and $ffmpeg) {
        $genJpg = Join-Path $InputDir "$stem.jpg"
        $previewFile = Invoke-ExtractPreview $ffmpeg $video.FullName $genJpg $meta.duration_sec
        if ($previewFile) { $generatedPreviews++ }
    }
    $animPreviewFile = Find-PreviewVideoFile $InputDir $stem
    if (-not $animPreviewFile -and $ffmpeg -and $animEncoder) {
        $animPreviewFile = Invoke-ExtractAnimatedPreview $ffmpeg $animEncoder $video.FullName $InputDir $stem $meta.duration_sec
        if ($animPreviewFile) { $generatedAnimPreviews++ }
    }

    $previewName = if ($previewFile) { [Uri]::EscapeDataString($previewFile.Name) } else { [Uri]::EscapeDataString("$stem.jpg") }
    $videoName = [Uri]::EscapeDataString($video.Name)
    $animUrl = if ($animPreviewFile) { "$previewBaseUrl/$([Uri]::EscapeDataString($animPreviewFile.Name))" } else { $null }
    $animBytes = if ($animPreviewFile) { [int64]$animPreviewFile.Length } else { $null }

    $uploadFiles.Add($video.FullName)
    if ($previewFile) { $uploadFiles.Add($previewFile.FullName) }
    if ($animPreviewFile) { $uploadFiles.Add($animPreviewFile.FullName) }

    $items.Add([ordered]@{
        id = $id
        title_en = $stem
        title_vi = $stem
        kind = "video"
        resolution = $meta.resolution
        fps = $meta.fps
        duration_sec = $meta.duration_sec
        has_audio = $meta.has_audio
        size_bytes = [int64]$video.Length
        sha256 = $hash
        download_url = "$releaseBaseUrl/$videoName"
        preview_url = "$previewBaseUrl/$previewName"
        preview_video_url = $animUrl
        preview_video_bytes = $animBytes
        tags = @()
        license = "TODO"
    })
}

$manifest = [ordered]@{
    schema_version = 1
    items = $items
}

$outParent = Split-Path -Parent $OutFile
if ($outParent -and -not (Test-Path -LiteralPath $outParent)) {
    New-Item -ItemType Directory -Path $outParent -Force | Out-Null
}
$json = $manifest | ConvertTo-Json -Depth 6
$utf8NoBom = New-Object System.Text.UTF8Encoding($false)
[System.IO.File]::WriteAllText($OutFile, $json + "`n", $utf8NoBom)
$outResolved = (Resolve-Path -LiteralPath $OutFile).Path
$uploadFiles.Add($outResolved)

Write-Host "Wrote $($items.Count) catalog item(s) to $outResolved (ffmpeg: $([bool]$ffmpeg), ffprobe: $([bool]$ffprobe), anim_encoder: $animEncoder, generated_previews: $generatedPreviews, generated_anim_previews: $generatedAnimPreviews, preview_source: $PreviewSource)"
Write-Host "Files ready to upload:"
foreach ($uf in $uploadFiles) { Write-Host "  - $uf" }
Write-Host "Create Release: https://github.com/$cleanRepo/releases/new?tag=$cleanTag"
