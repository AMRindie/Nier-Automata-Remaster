# Starts, stops and reports diagnostics runs of the bridge (crates/na_bridge/src/diag.rs).
#
#   powershell -File tools\diag.ps1 start [-Name rt-on]   # a run goes on while diag.on is in the dump folder
#   powershell -File tools\diag.ps1 stop
#   powershell -File tools\diag.ps1 status
#   powershell -File tools\diag.ps1 report [-Last 2]      # tools\diag_report.py on the latest runs
#
# The game may be running or not: the bridge looks for diag.on every 20
# frames, and a run starts (or, with another name, starts afresh) when it
# sees it. Each run writes into na_bridge_dump\diag\<name>_<time>\. While a
# run is on, F9 in the game takes a bookmark: pictures of the moment (ours,
# the leftovers marked, levels of detail, texel density, shadow, GI, albedo,
# the game's own), a frame trace and a burst. The bridge must have been
# installed with -Dump (tools\bridge.ps1 install -Dump).
param(
    [Parameter(Position = 0)] [ValidateSet("start", "stop", "status", "report")] [string] $Action = "status",
    [string] $Name = "run",
    [int] $Last = 1,
    [string] $Game = $(if ($env:NA_GAME) { $env:NA_GAME } else { "C:\Program Files (x86)\Steam\steamapps\common\NieRAutomata" })
)

$dumps = Join-Path $Game "na_bridge_dump"
$on = Join-Path $dumps "diag.on"
$runs = Join-Path $dumps "diag"

switch ($Action) {
    "start" {
        if (-not (Test-Path $dumps)) { Write-Output "no dump folder at ${dumps}: install the bridge with -Dump first"; exit 2 }
        # No BOM: the bridge reads the name as it is.
        [System.IO.File]::WriteAllText($on, $Name)
        Write-Output "diag.on says '$Name': the run starts within a moment of the game drawing frames"
    }
    "stop" {
        if (Test-Path $on) { [System.IO.File]::Delete($on); Write-Output "diag.on removed: the run ends within a moment" }
        else { Write-Output "no run was on" }
    }
    "status" {
        if (Test-Path $on) { Write-Output "a run is asked for: '$([System.IO.File]::ReadAllText($on).Trim())'" } else { Write-Output "no run asked for" }
        if (Test-Path $runs) {
            Get-ChildItem $runs -Directory | Sort-Object LastWriteTime | Select-Object -Last 5 | ForEach-Object {
                $frames = Join-Path $_.FullName "frames.csv"
                $size = if (Test-Path $frames) { "{0:N1} MB of frames" -f ((Get-Item $frames).Length / 1MB) } else { "no frames yet" }
                $marks = @(Get-ChildItem (Join-Path $_.FullName "marks") -Directory -ErrorAction SilentlyContinue).Count
                Write-Output ("  {0}  {1}, {2} bookmarks, last written {3}" -f $_.Name, $size, $marks, $_.LastWriteTime)
            }
        }
    }
    "report" {
        & python -I (Join-Path $PSScriptRoot "diag_report.py") --last $Last
    }
}
