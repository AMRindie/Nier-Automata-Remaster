# Sends key presses to the game as hardware scan codes, for driving it from a
# script (menus, loading a save) while testing the bridge.
#
#   powershell -File tools\send_keys.ps1 enter down enter
#   powershell -File tools\send_keys.ps1 -HoldMs 1500 w        # hold W for 1.5 s
#   powershell -File tools\send_keys.ps1 look:600,0            # move the mouse: turns the camera right
#
# `look:dx,dy` moves the mouse by that many counts, in small steps over about
# a third of a second, as a hand would.
#
# Keys are only sent while the target process owns the foreground window, so
# nothing is ever typed into another application. Exit code 3 means the game
# wasn't in the foreground and nothing was sent.
param(
    [Parameter(Position = 0, ValueFromRemainingArguments = $true)] [string[]] $Keys,
    [int] $HoldMs = 90,
    [int] $GapMs = 250,
    [string] $Process = "NieRAutomata"
)

Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;

public static class NaInput {
    [StructLayout(LayoutKind.Sequential)]
    public struct KEYBDINPUT { public ushort wVk; public ushort wScan; public uint dwFlags; public uint time; public IntPtr dwExtraInfo; }

    // 40 bytes on x64: type, padding, then a 32-byte union.
    [StructLayout(LayoutKind.Explicit, Size = 40)]
    public struct INPUT { [FieldOffset(0)] public uint type; [FieldOffset(8)] public KEYBDINPUT ki; }

    [DllImport("user32.dll", SetLastError = true)] static extern uint SendInput(uint count, INPUT[] inputs, int size);
    [DllImport("user32.dll")] static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr window, out uint processId);

    public static uint ForegroundProcessId() {
        uint pid;
        GetWindowThreadProcessId(GetForegroundWindow(), out pid);
        return pid;
    }

    [StructLayout(LayoutKind.Sequential)]
    public struct MOUSEINPUT { public int dx; public int dy; public uint mouseData; public uint dwFlags; public uint time; public IntPtr dwExtraInfo; }

    [StructLayout(LayoutKind.Explicit, Size = 40)]
    public struct MOUSE { [FieldOffset(0)] public uint type; [FieldOffset(8)] public MOUSEINPUT mi; }

    [DllImport("user32.dll", EntryPoint = "SendInput", SetLastError = true)] static extern uint SendMouse(uint count, MOUSE[] inputs, int size);

    public static void Move(int dx, int dy) {
        var input = new MOUSE[1];
        input[0].type = 0; // INPUT_MOUSE
        input[0].mi.dx = dx; input[0].mi.dy = dy;
        input[0].mi.dwFlags = 0x0001u; // MOVE, relative
        SendMouse(1, input, 40);
    }

    public static void Key(ushort scan, bool extended, bool up) {
        var input = new INPUT[1];
        input[0].type = 1; // INPUT_KEYBOARD
        input[0].ki.wScan = scan;
        input[0].ki.dwFlags = 0x0008u | (extended ? 0x0001u : 0u) | (up ? 0x0002u : 0u); // SCANCODE | EXTENDEDKEY | KEYUP
        SendInput(1, input, 40);
    }
}
"@

# name -> (scan code, extended)
$map = @{
    enter = @(0x1C, $false); esc = @(0x01, $false); space = @(0x39, $false); tab = @(0x0F, $false); backspace = @(0x0E, $false)
    up = @(0x48, $true); down = @(0x50, $true); left = @(0x4B, $true); right = @(0x4D, $true)
    w = @(0x11, $false); a = @(0x1E, $false); s = @(0x1F, $false); d = @(0x20, $false)
    e = @(0x12, $false); f = @(0x21, $false); q = @(0x10, $false); shift = @(0x2A, $false)
    f1 = @(0x3B, $false)
}

function Test-GameForeground {
    $p = Get-Process -Id ([NaInput]::ForegroundProcessId()) -ErrorAction SilentlyContinue
    return ($null -ne $p -and $p.ProcessName -eq $Process)
}

foreach ($key in $Keys) {
    $k = $key.ToLower()
    if ($k -match '^look:(-?\d+),(-?\d+)$') {
        if (-not (Test-GameForeground)) { Write-Output "$Process is not in the foreground; '$key' not sent"; exit 3 }
        $steps = 20
        for ($i = 1; $i -le $steps; $i++) {
            # Whole counts each step, adding up to exactly what was asked for.
            $dx = [int]([math]::Round([int]$Matches[1] * $i / $steps) - [math]::Round([int]$Matches[1] * ($i - 1) / $steps))
            $dy = [int]([math]::Round([int]$Matches[2] * $i / $steps) - [math]::Round([int]$Matches[2] * ($i - 1) / $steps))
            [NaInput]::Move($dx, $dy)
            Start-Sleep -Milliseconds 16
        }
        Write-Output "sent $k"
        Start-Sleep -Milliseconds $GapMs
        continue
    }
    if (-not $map.ContainsKey($k)) { Write-Output "unknown key: $key"; exit 2 }
    if (-not (Test-GameForeground)) { Write-Output "$Process is not in the foreground; '$key' not sent"; exit 3 }
    [NaInput]::Key($map[$k][0], $map[$k][1], $false)
    Start-Sleep -Milliseconds $HoldMs
    [NaInput]::Key($map[$k][0], $map[$k][1], $true)
    Write-Output "sent $k"
    Start-Sleep -Milliseconds $GapMs
}
