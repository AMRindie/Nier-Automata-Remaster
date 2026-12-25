# A tour for looking at the remake view: loads a save, and at each stop
# captures the same view twice, drawn by our renderer and by the game's own.
# Override files in the dump folder only. Ends with "TOUR DONE".
#
#   powershell -File tools\tour.ps1 -Slot 3 -Name t3 -Stops "stay;fence;look:900,0;look:900,0;w:3000"
#
# A stop is "stay", "fence" (the walk to the fence), "look:dx,dy",
# "<key>:<ms>" (hold a movement key), "trace" (a full frame trace), or
# "debug:<view>" (albedo, normal, mask, shadow, layers, lod or sway, as our renderer draws it).
param([int] $Slot = 3, [string] $Name = "tour", [string] $Stops = "stay", [switch] $NoRestart, [switch] $NoInstall, [string] $View = "0 10 0.25 1 0")
$tools = $PSScriptRoot
. "$tools\game_helpers.ps1"
$on = Join-Path $NaDump "remake.on"

if (-not $NoRestart) {
    & "$tools\close_game.ps1" -Force | Out-Null
    Start-Sleep -Seconds 3
    if (-not $NoInstall) { powershell -File "$tools\bridge.ps1" install -Dump | Out-Null }
    foreach ($flag in "remake.off", "remake.onepass", "remake.who", "remake.debug", "remake.lod") { Clear-Flag $flag }
    Set-Content -Path $on -Value $View
    & "$tools\load_save.ps1" -Slot $Slot
    if (-not (Get-Process -Name NieRAutomata -ErrorAction SilentlyContinue)) { Write-Output "the game isn't running; TOUR FAILED"; return }
    Start-Sleep -Seconds 6
}
$at = 0
foreach ($stop in ($Stops -split ";")) {
    if ($stop -eq "fence") { Move-ToFence }
    elseif ($stop -like "debug:*") {
        # One of our renderer's views of its own workings, where we stand.
        $which = $stop.Substring(6)
        Clear-Flag "remake.off"
        Set-Content -Path $on -Value $View
        Set-Content -Path (Join-Path $NaDump "remake.debug") -Value $which
        Start-Sleep -Milliseconds 1500
        Save-Capture ("{0}_{1}_{2}" -f $Name, $at, $which)
        Clear-Flag "remake.debug"
        $at++
        continue
    }
    elseif ($stop -eq "trace") {
        # One frame in full, with the view on: who made each draw is in draws.csv.
        Clear-Flag "remake.off"
        Set-Content -Path $on -Value $View
        Start-Sleep -Seconds 4
        Save-Trace ("{0}_{1}_trace" -f $Name, $at)
        $at++
        continue
    }
    elseif ($stop -like "look:*") { & "$tools\send_keys.ps1" $stop | Out-Null }
    elseif ($stop -match "^([a-z]+):(\d+)$") { & "$tools\send_keys.ps1" $Matches[1] -HoldMs ([int] $Matches[2]) | Out-Null }
    Clear-Flag "remake.off"
    Set-Content -Path $on -Value $View
    Start-Sleep -Seconds 5
    Save-Capture ("{0}_{1}_ours" -f $Name, $at)
    # What the game still draws of the scene, painted over.
    Set-Flag "remake.who"
    Start-Sleep -Milliseconds 900
    Save-Capture ("{0}_{1}_who" -f $Name, $at)
    Clear-Flag "remake.who"
    Set-Flag "remake.off"
    Start-Sleep -Milliseconds 1200
    Save-Capture ("{0}_{1}_game" -f $Name, $at)
    Clear-Flag "remake.off"
    Write-Output ("stop {0}: {1}" -f $at, $stop)
    $at++
}
Clear-Flag "remake.on"
Clear-Flag "remake.off"
Clear-Flag "remake.who"
Show-Log "remake view: [0-9]+ models|besides the scenery|matched no|is left to the game|left out|TROUBLE|the camera is at|unavailable|can't be drawn|wgpu|error|panic" 12 | ForEach-Object { if ($_.Length -gt 420) { $_.Substring(0, 420) } else { $_ } }
Write-Output "TOUR DONE"
