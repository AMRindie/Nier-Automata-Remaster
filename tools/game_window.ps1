# Inspects, minimizes or restores the game's window, for testing how the bridge
# copes with losing and regaining the display (the alt-tab path).
#
#   powershell -File tools\game_window.ps1 info
#   powershell -File tools\game_window.ps1 minimize
#   powershell -File tools\game_window.ps1 restore
param(
    [Parameter(Position = 0)] [ValidateSet("info", "minimize", "restore")] [string] $Action = "info",
    [string] $Process = "NieRAutomata"
)

Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;

public static class NaWindow {
    [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }

    [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr window, int command);
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr window);
    [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] public static extern bool IsIconic(IntPtr window);
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr window, out RECT rect);
    [DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr window, out RECT rect);
    [DllImport("user32.dll", EntryPoint = "GetWindowLongPtrW")] public static extern IntPtr GetWindowLongPtr(IntPtr window, int index);
    [DllImport("user32.dll")] static extern void keybd_event(byte vk, byte scan, uint flags, UIntPtr extra);

    // Windows only lets a process take the foreground if it recently received
    // input; a tap of Alt counts, which is the usual way a script earns it.
    public static void TapAlt() {
        keybd_event(0x12, 0, 0, UIntPtr.Zero);
        keybd_event(0x12, 0, 2, UIntPtr.Zero);
    }
}
"@

$game = Get-Process -Name $Process -ErrorAction SilentlyContinue | Where-Object { $_.MainWindowHandle -ne 0 } | Select-Object -First 1
if ($null -eq $game) { Write-Output "$Process has no window"; exit 3 }
$window = $game.MainWindowHandle

switch ($Action) {
    "minimize" { [void][NaWindow]::ShowWindow($window, 6) }
    "restore" {
        [NaWindow]::TapAlt()
        [void][NaWindow]::ShowWindow($window, 9)
        [void][NaWindow]::SetForegroundWindow($window)
    }
}
Start-Sleep -Milliseconds 300

$outer = New-Object NaWindow+RECT
$client = New-Object NaWindow+RECT
[void][NaWindow]::GetWindowRect($window, [ref] $outer)
[void][NaWindow]::GetClientRect($window, [ref] $client)
$style = [NaWindow]::GetWindowLongPtr($window, -16).ToInt64()
$kind = if ($style -band 0x00C00000) { "captioned window" } elseif ($style -band 0x80000000) { "popup (borderless or exclusive)" } else { "plain" }
Write-Output ("{0}: window {1},{2} {3}x{4}, client {5}x{6}, {7}, minimized={8}, foreground={9}" -f `
    $Action, $outer.Left, $outer.Top, ($outer.Right - $outer.Left), ($outer.Bottom - $outer.Top), `
    $client.Right, $client.Bottom, $kind, [NaWindow]::IsIconic($window), ([NaWindow]::GetForegroundWindow() -eq $window))
