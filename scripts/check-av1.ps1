# End-to-end AV1 verification suite for Windows (hardware + software AV1).
# Run via: pwsh -File scripts/check-av1.ps1
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false

$root = Split-Path $PSScriptRoot
Set-Location $root

$results = [System.Collections.Generic.List[object]]::new()
function Record-Result([string]$Name, [bool]$Passed, [string]$Detail) {
    $results.Add([PSCustomObject]@{ Step = $Name; Status = $(if ($Passed) { 'PASS' } else { 'FAIL' }); Detail = $Detail })
    $tag = if ($Passed) { 'PASS' } else { 'FAIL' }
    Write-Host "[$tag] $Name - $Detail"
}

Write-Host '=== 1. Workspace Check & Clippy ==='
cargo check --workspace --all-targets
if ($LASTEXITCODE -ne 0) {
    Record-Result 'cargo check --workspace --all-targets' $false "exit $LASTEXITCODE"
    throw 'Workspace check failed'
}
Record-Result 'cargo check --workspace --all-targets' $true 'clean'

cargo clippy --workspace --all-targets
if ($LASTEXITCODE -ne 0) {
    Record-Result 'cargo clippy --workspace --all-targets' $false "exit $LASTEXITCODE"
    throw 'Workspace clippy failed'
}
Record-Result 'cargo clippy --workspace --all-targets' $true 'clean'

Write-Host '=== 2. Forbidden Media Crates / Zero Changes in Cargo.lock ==='
git diff --quiet Cargo.lock
$lockUnchanged = ($LASTEXITCODE -eq 0)
$lockText = Get-Content Cargo.lock -Raw
$banned = @('name = "av1-grain"', 'name = "rav1e"', 'name = "mp4"', 'name = "mp4parse"', 'name = "bitstream-io"', 'name = "openh264"', 'name = "ffmpeg-next"', 'name = "gstreamer"')
$foundBanned = @($banned | Where-Object { $lockText -match [regex]::Escape($_) })
if (-not $lockUnchanged -or $foundBanned.Count -gt 0) {
    Record-Result 'Cargo.lock zero-new-media-crates' $false "unchanged=$lockUnchanged banned=$($foundBanned -join ',')"
    throw "Cargo.lock check failed"
}
Record-Result 'Cargo.lock zero-new-media-crates' $true 'clean (unchanged)'

Write-Host '=== 3. Tier 1 Unit Tests (capture + media + app AV1/UI) ==='
cargo test -p capture
$capOk = ($LASTEXITCODE -eq 0)
Record-Result 'Tier 1: capture unit tests' $capOk "exit $LASTEXITCODE"
if (-not $capOk) { throw 'capture unit tests failed' }

cargo test -p media fast_probe
$mediaAv1Ok = ($LASTEXITCODE -eq 0)
cargo test -p media cross_codec
$mediaScaleOk = ($LASTEXITCODE -eq 0)
Record-Result 'Tier 1: media AV1 fast_probe + cross_codec tests' ($mediaAv1Ok -and $mediaScaleOk) "probe=$mediaAv1Ok scale=$mediaScaleOk"
if (-not ($mediaAv1Ok -and $mediaScaleOk)) { throw 'media AV1 unit tests failed' }

$mediaFullOut = cargo test -p media 2>&1 | Out-String
$mediaOk = ($LASTEXITCODE -eq 0)
if ($mediaOk) {
    Record-Result 'Tier 1: media full unit suite' $true 'all passed'
} else {
    $ffmpegVer = (ffmpeg -version 2>&1 | Select-Object -First 1)
    Record-Result 'Tier 1: media full unit suite (non-blocking if host ffmpeg != 9.0.2)' $false "failed (host: $ffmpegVer)"
    Write-Host ($mediaFullOut.Split("`n") | Where-Object { $_ -match 'FAILED|failures:' -or $_ -match 'test result:' } | Out-String)
}

cargo test -p hasteclip legacy_settings_json_defaults_to_h264
$s1 = ($LASTEXITCODE -eq 0)
cargo test -p hasteclip settings_ui
$s2 = ($LASTEXITCODE -eq 0)
cargo test -p hasteclip export_ui
$s3 = ($LASTEXITCODE -eq 0)
cargo test -p hasteclip free_up::tests
$s4 = ($LASTEXITCODE -eq 0)
cargo test -p hasteclip links::tests::a_clip_goes_as_it_is_unless_its_picture_changes
$s5 = ($LASTEXITCODE -eq 0)
cargo test -p hasteclip links::tests::av1_clip_always_transcodes_to_h264_for_web_links
$s6 = ($LASTEXITCODE -eq 0)
cargo test -p hasteclip links::tests::the_dialog_says_what_goes_up
$s7 = ($LASTEXITCODE -eq 0)
$appOk = ($s1 -and $s2 -and $s3 -and $s4 -and $s5 -and $s6 -and $s7)
Record-Result 'Tier 1: app settings/export/free_up/links tests' $appOk 'AV1 UI + settings tests'
if (-not $appOk) { throw 'app AV1/UI unit tests failed' }

Write-Host '=== 4. Tier 2 & 3 Hardware/Software AV1 Round-Trip & E2E Tests ==='
cargo test -p capture av1 -- --ignored --nocapture --test-threads=1
$t23Cap = ($LASTEXITCODE -eq 0)
Record-Result 'Tier 2 & 3: capture AV1 GPU+SW+WinRecorder tests' $t23Cap "exit $LASTEXITCODE"
if (-not $t23Cap) { throw 'capture ignored AV1 tests failed' }

cargo test -p media av1 -- --ignored --nocapture --test-threads=1
$t3Media = ($LASTEXITCODE -eq 0)
Record-Result 'Tier 3: media AV1 GPU export & H264 link transcode' $t3Media "exit $LASTEXITCODE"
if (-not $t3Media) { throw 'media ignored AV1 test failed' }

Write-Host '=== 5. Tier 4 Live Desktop AV1 Record + Direct GPU Decode Bench ==='
$env:CODEC = 'av1'
$env:DURATION = '3'
$recOut = cargo run --release -p capture --example record 2>&1 | Out-String
$recExit = $LASTEXITCODE
Remove-Item Env:CODEC -ErrorAction SilentlyContinue
Remove-Item Env:DURATION -ErrorAction SilentlyContinue
Write-Host $recOut
$recordedFile = $null
if ($recExit -eq 0 -and $recOut -match 'Some\("([^"]+\.mp4)"\)') {
    $recordedFile = $Matches[1].Replace('\\', '\')
}
$recOk = ($recExit -eq 0 -and $recordedFile -and (Test-Path $recordedFile))
Record-Result 'Tier 4: live 3s AV1 desktop record' $recOk $(if ($recordedFile) { $recordedFile } else { 'no output file' })
if (-not $recOk) { throw 'live AV1 desktop recording failed' }

try {
    $probeLine = ffprobe -v error -select_streams v:0 -count_frames -show_entries stream=codec_name,nb_read_frames -of default=nw=1 "$recordedFile" | Out-String
    if ($probeLine -notmatch 'codec_name=av1' -or $probeLine -notmatch 'nb_read_frames=(\d+)') {
        throw "Unexpected ffprobe output for recorded clip:`n$probeLine"
    }
    $frameCount = [int]$Matches[1]
    if ($frameCount -lt 60) { throw "Too few frames recorded: $frameCount" }
    Record-Result 'Tier 4: ffprobe confirms AV1 recording' $true "$frameCount frames"

    $env:VERIFY = '50'
    $env:FRAMES = "$frameCount"
    $benchOut = cargo run --release -p capture --example decode_bench -- "$recordedFile" 2>&1 | Out-String
    $benchExit = $LASTEXITCODE
    Remove-Item Env:VERIFY -ErrorAction SilentlyContinue
    Remove-Item Env:FRAMES -ErrorAction SilentlyContinue
    Write-Host $benchOut
    $benchOk = ($benchExit -eq 0 -and $benchOut -match 'direct' -and $benchOut -match '0 differences')
    Record-Result 'Tier 4: direct GPU decode + VERIFY=50' $benchOk $(if ($benchOk) { 'direct == reader (0 differences)' } else { "exit $benchExit" })
    if (-not $benchOk) { throw 'decode_bench VERIFY failed' }

    $speedOut = cargo run --release -p capture --example decode_bench -- "$recordedFile" 2>&1 | Out-String
    Write-Host $speedOut
} finally {
    if ($recordedFile -and (Test-Path $recordedFile)) {
        Remove-Item -Force $recordedFile -ErrorAction SilentlyContinue
    }
}

Write-Host ''
Write-Host '=== AV1 Verification Summary ==='
$results | Format-Table -AutoSize
