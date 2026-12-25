# Helpers for driving a test session of the game with the bridge installed.
# Dot-source it:   . "$PSScriptRoot\game_helpers.ps1"   (or with the full path)
#
#   Save-Capture name [-Half]      ask the bridge for a frame, save shots\bridge\<name>.png
#   Set-Flag name / Clear-Flag name   create or delete a request file in the dump folder
#   Save-Trace name                ask for a frame trace, copy it to shots\<name>
#   Move-ToFence                   from the slot 3 spawn, walk to the sunlit fence
#   Show-Log pattern [count]       the last matching lines of the bridge's log
#
# Flags the bridge reads from the dump folder, which override the settings
# file (na_bridge_settings.txt, na_settings) while they exist: shaders.off,
# ao.off, shadows.native, shadows.nomid, and remake.on, which switches the
# remake view on; it may hold its split, gain, sky light and haze, e.g.
#   Set-Content (Join-Path $NaDump "remake.on") "0.5 10 0.25"   # split down the middle
#
# The game is closed with close_game.ps1, never by killing the process: that
# script checks nobody is playing first.

$NaRepo = Split-Path $PSScriptRoot -Parent
$NaGame = if ($env:NA_GAME) { $env:NA_GAME } else { "C:\Program Files (x86)\Steam\steamapps\common\NieRAutomata" }
$NaDump = Join-Path $NaGame "na_bridge_dump"

function Set-Flag([string] $name) { New-Item -ItemType File -Force (Join-Path $NaDump $name) | Out-Null }

function Clear-Flag([string] $name) {
    $path = Join-Path $NaDump $name
    if (Test-Path $path) { [System.IO.File]::Delete($path) }
}

function Save-Capture([string] $name, [switch] $Half) {
    $capture = Join-Path $NaDump "capture.png"
    $before = if (Test-Path $capture) { (Get-Item $capture).LastWriteTimeUtc } else { [datetime]::MinValue }
    Set-Content -Path (Join-Path $NaDump "capture.request") -Value $(if ($Half) { "half" } else { "full" })
    for ($i = 0; $i -lt 40; $i++) {
        Start-Sleep -Milliseconds 250
        if ((Test-Path $capture) -and (Get-Item $capture).LastWriteTimeUtc -gt $before) {
            Start-Sleep -Milliseconds 200
            Copy-Item $capture (Join-Path $NaRepo "shots\bridge\$name.png") -Force
            return
        }
    }
    Write-Output "no capture arrived for $name"
}

# A burst: $Frames consecutive frames at half size, as <name>_00.png and so
# on. For seeing what moves from one frame to the next.
function Save-Burst([string] $name, [int] $Frames = 8) {
    $last = Join-Path $NaDump ("burst_{0:00}.png" -f ($Frames - 1))
    $before = if (Test-Path $last) { (Get-Item $last).LastWriteTimeUtc } else { [datetime]::MinValue }
    Set-Content -Path (Join-Path $NaDump "burst.request") -Value $Frames
    for ($i = 0; $i -lt 80; $i++) {
        Start-Sleep -Milliseconds 250
        if ((Test-Path $last) -and (Get-Item $last).LastWriteTimeUtc -gt $before) {
            Start-Sleep -Milliseconds 300
            for ($frame = 0; $frame -lt $Frames; $frame++) {
                Copy-Item (Join-Path $NaDump ("burst_{0:00}.png" -f $frame)) (Join-Path $NaRepo ("shots\bridge\{0}_{1:00}.png" -f $name, $frame)) -Force
            }
            return
        }
    }
    Write-Output "no burst arrived for $name"
}

function Save-Trace([string] $name) {
    $started = (Get-Date).ToUniversalTime()
    Set-Flag "trace.request"
    $deadline = (Get-Date).AddSeconds(150)
    while ((Get-Date) -lt $deadline) {
        Start-Sleep -Seconds 2
        # By when frame.txt was written, not by folder name: a trace of the
        # same frame number as an earlier run's reuses that run's folder.
        $done = Get-ChildItem $NaDump -Directory -Filter "trace_*" | Where-Object {
            $frame = Join-Path $_.FullName "frame.txt"
            (Test-Path $frame) -and (Get-Item $frame).LastWriteTimeUtc -gt $started
        } | Select-Object -First 1
        if ($done) {
            $target = Join-Path $NaRepo "shots\$name"
            if (Test-Path $target) { $target = "$target`_$((Get-Date).ToString('HHmmss'))" }
            Copy-Item $done.FullName $target -Recurse
            Write-Output "trace: $target"
            return
        }
    }
    Write-Output "no trace arrived for $name"
}

function Move-ToFence {
    $keys = Join-Path $PSScriptRoot "send_keys.ps1"
    $steps = @(@("s", 1400, 0), @("d", 900, 2), @("d", 600, 0), @("w", 5000, 2), @("s", 4500, 0), @("d", 2500, 2), @("s", 3500, 2), @("d", 5000, 3), @("a", 1800, 4))
    foreach ($step in $steps) {
        & $keys -HoldMs $step[1] $step[0] | Out-Null
        if ($LASTEXITCODE -eq 3) { Write-Output "the game lost focus during the walk"; return }
        Start-Sleep -Seconds $step[2]
    }
}

function Show-Log([string] $pattern, [int] $count = 10) {
    Get-Content (Join-Path $NaGame "na_bridge.log") | Select-String $pattern | Select-Object -Last $count | ForEach-Object { $_.Line }
}

# Waits until the picture has stopped moving: after input the game's camera
# keeps swinging round behind the character for a while, and two captures
# taken through that can't be compared. Looks at the top third of the frame,
# which the character and the pod aren't in. Returns $true if it settled.
function Wait-Still([int] $Seconds = 40) {
    $compare = "from PIL import Image, ImageChops; import sys; a = Image.open(sys.argv[1]).convert('L'); b = Image.open(sys.argv[2]).convert('L'); box = (0, 0, a.width, a.height // 3); d = ImageChops.difference(a.crop(box), b.crop(box)).histogram(); n = sum(d); print(sum(i * c for i, c in enumerate(d)) / n)"
    $a = Join-Path $NaRepo "shots\bridge\still_a.png"; $b = Join-Path $NaRepo "shots\bridge\still_b.png"
    $deadline = (Get-Date).AddSeconds($Seconds)
    Save-Capture "still_a" -Half
    while ((Get-Date) -lt $deadline) {
        Start-Sleep -Milliseconds 1200
        Save-Capture "still_b" -Half
        if ([double](python -c $compare $a $b) -lt 1.0) { return $true }
        Copy-Item $b $a -Force
    }
    return $false
}
