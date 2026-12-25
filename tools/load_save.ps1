# Starts the game through Steam and drives its menus into gameplay on a save,
# then asks the bridge for a capture. For testing the bridge in the real game.
#
#   powershell -File tools\load_save.ps1 -Slot 3 -Out shots\bridge\gameplay.png
#
# Only menu navigation is sent (title, Continue, the slot, Yes, Start Game):
# no save or access-point menu is opened, so the saves stay as they are. Keys
# go through send_keys.ps1, which refuses to type unless the game has focus;
# if it loses focus on the way, this stops with exit code 3.
param(
    [ValidateRange(1, 3)] [int] $Slot = 1,
    [string] $Out = "",
    [string] $Game = $(if ($env:NA_GAME) { $env:NA_GAME } else { "C:\Program Files (x86)\Steam\steamapps\common\NieRAutomata" }),
    [int] $LogoSeconds = 32,
    [int] $LoadSeconds = 28
)

$keys = Join-Path $PSScriptRoot "send_keys.ps1"
function Send([string[]] $names, [double] $thenWait) {
    & $keys @names | Out-Null
    if ($LASTEXITCODE -eq 3) { Write-Output "the game lost focus; stopping"; exit 3 }
    Start-Sleep -Milliseconds ([int]($thenWait * 1000))
}

if (Get-Process -Name NieRAutomata -ErrorAction SilentlyContinue) { Write-Output "the game is already running"; exit 2 }
Start-Process "steam://rungameid/524220"
$deadline = (Get-Date).AddSeconds(90)
while (-not (Get-Process -Name NieRAutomata -ErrorAction SilentlyContinue | Where-Object { $_.MainWindowHandle -ne 0 })) {
    if ((Get-Date) -gt $deadline) { Write-Output "the game didn't start"; exit 2 }
    Start-Sleep -Milliseconds 500
}
Start-Sleep -Seconds $LogoSeconds            # logos, then "Press Any Button"

Send @("enter") 3                            # title -> main menu, Continue selected
Send @("enter") 4                            # Continue -> the save list, slot 1 selected
for ($i = 1; $i -lt $Slot; $i++) { Send @("s") 0.4 }
Send @("enter") 2                            # "Load this save file?" (No selected)
Send @("a") 0.5                              # -> Yes
Send @("enter") 20                           # loads; ends on START MENU, Start Game selected
Send @("enter") $LoadSeconds                 # -> gameplay

$dump = Join-Path $Game "na_bridge_dump"
if ($Out -ne "" -and (Test-Path $dump)) {
    $capture = Join-Path $dump "capture.png"
    if (Test-Path $capture) { Remove-Item $capture -Force -Confirm:$false }
    New-Item -ItemType File -Force (Join-Path $dump "capture.request") | Out-Null
    for ($i = 0; $i -lt 40 -and -not (Test-Path $capture); $i++) { Start-Sleep -Milliseconds 250 }
    if (Test-Path $capture) { Copy-Item $capture $Out -Force; Write-Output "capture: $Out" } else { Write-Output "no capture arrived" }
}
Write-Output "in game on slot $Slot"
