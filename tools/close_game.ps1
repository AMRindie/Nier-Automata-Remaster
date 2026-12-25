# Closes the game, but only if nobody is playing it.
#
#   powershell -File tools\close_game.ps1            # exit 0 closed (or not running), 3 someone is playing
#   powershell -File tools\close_game.ps1 -Force     # close regardless
#
# Test runs start the game and leave it open, and the person whose game it is
# sometimes picks up the controls in the middle of one. Killing the process
# then throws away whatever they were doing. So this refuses to close if:
#
#   * the keyboard or mouse was used in the last -IdleSeconds seconds, or
#   * a controller's state changes while it watches (XInput packet numbers)
#
# The picture is no guide: when the player stands still the game's camera
# drifts around them on its own, so the scene moves with nobody there. (An
# earlier version compared two captures and refused to close an idle game.)
#
# Keys sent by send_keys.ps1 count as keyboard input, so call this at least
# -IdleSeconds after a script last sent any.
param(
    [switch] $Force,
    [int] $IdleSeconds = 20,
    [int] $WatchSeconds = 5
)

if (-not (Get-Process -Name NieRAutomata -ErrorAction SilentlyContinue)) { Write-Output "the game isn't running"; exit 0 }

Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;

public static class NaActivity {
    [StructLayout(LayoutKind.Sequential)] struct LASTINPUTINFO { public uint cbSize; public uint dwTime; }
    [StructLayout(LayoutKind.Sequential)] struct XINPUT_STATE { public uint dwPacketNumber; public ushort wButtons; public byte bLeftTrigger, bRightTrigger; public short sThumbLX, sThumbLY, sThumbRX, sThumbRY; }
    [DllImport("user32.dll")] static extern bool GetLastInputInfo(ref LASTINPUTINFO info);
    [DllImport("kernel32.dll")] static extern uint GetTickCount();
    [DllImport("xinput1_4.dll")] static extern uint XInputGetState(uint user, out XINPUT_STATE state);

    // Seconds since the last keyboard or mouse input, system-wide.
    public static double SecondsSinceInput() {
        var info = new LASTINPUTINFO(); info.cbSize = 8;
        return GetLastInputInfo(ref info) ? (GetTickCount() - info.dwTime) / 1000.0 : 0;
    }

    // The four controllers' packet numbers, 0 for one that isn't connected.
    // A number changes whenever its controller's state does.
    public static string Controllers() {
        var packets = new string[4];
        for (uint i = 0; i < 4; i++) { XINPUT_STATE s; packets[i] = XInputGetState(i, out s) == 0 ? (s.dwPacketNumber + 1).ToString() : "0"; }
        return String.Join(",", packets);
    }
}
"@

$reasons = @()
if (-not $Force) {
    $controllers = [NaActivity]::Controllers()
    Start-Sleep -Seconds $WatchSeconds
    if ($controllers -ne [NaActivity]::Controllers()) { $reasons += "a controller is in use" }
    $idle = [NaActivity]::SecondsSinceInput()
    if ($idle -lt $IdleSeconds) { $reasons += ("the keyboard or mouse was used {0:N0} s ago" -f $idle) }
}
if ($reasons.Count -gt 0) {
    Write-Output ("someone may be playing; the game was left open: " + ($reasons -join "; "))
    exit 3
}
Stop-Process -Name NieRAutomata -Force -Confirm:$false
Write-Output "nobody was at the controls; the game has been closed"
