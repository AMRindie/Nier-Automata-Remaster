# Installs the bridge into the game folder, removes it, or reports what's there.
#
#   powershell -File tools\bridge.ps1 status
#   powershell -File tools\bridge.ps1 install [-Dump] [-Pack <dir>] [-ShadowScale <1-4>]   # after: cargo build --release -p na_bridge
#   powershell -File tools\bridge.ps1 uninstall
#
# The bridge is one file, `dinput8.dll`, beside the game's exe, plus
# `na_bridge.cfg`, which tells it where this repository's content pack is. It
# writes `na_bridge.log` there, and frame captures into `na_bridge_dump` when
# that folder exists (-Dump creates it). `na_bridge_settings.txt`, which the
# settings window (na_settings) writes, lives there too. Uninstalling deletes
# exactly those five.
# DLSS's and FSR's libraries (`nvngx_dlss.dll` and Ray Reconstruction's
# `nvngx_dlssd.dll` from the DLSS SDK, AMD's
# `amd_fidelityfx_loader_dx12.dll` and `amd_fidelityfx_upscaler_dx12.dll` from
# the FidelityFX SDK) go beside them too, where the SDKs are on this machine;
# uninstalling deletes them while they are still those copies.
# A `dinput8.dll` that isn't ours (another mod's) is never replaced or deleted.
param(
    [Parameter(Position = 0)] [ValidateSet("status", "install", "uninstall")] [string] $Action = "status",
    [string] $Game = $(if ($env:NA_GAME) { $env:NA_GAME } else { "C:\Program Files (x86)\Steam\steamapps\common\NieRAutomata" }),
    [switch] $Dump,
    # The content pack the bridge should use. Default: this repository's `pack`.
    [string] $Pack = "",
    # How many times larger the sun shadow atlas is made each way. 0 leaves
    # the bridge's default (2); 1 keeps the game's own size.
    [ValidateRange(0, 4)] [int] $ShadowScale = 0
)

$repo = Split-Path $PSScriptRoot -Parent
$built = Join-Path $repo "target\release\na_bridge.dll"
$dll = Join-Path $Game "dinput8.dll"
$cfg = Join-Path $Game "na_bridge.cfg"
$log = Join-Path $Game "na_bridge.log"
$dumps = Join-Path $Game "na_bridge_dump"
$settings = Join-Path $Game "na_bridge_settings.txt"
$vendor = @(
    $(if ($env:DLSS_SDK) { Join-Path $env:DLSS_SDK "lib/Windows_x86_64/rel/nvngx_dlss.dll" }),
    $(if ($env:DLSS_SDK) { Join-Path $env:DLSS_SDK "lib/Windows_x86_64/rel/nvngx_dlssd.dll" }),
    $(if ($env:FFX_SDK) { Join-Path $env:FFX_SDK "signedbin/amd_fidelityfx_loader_dx12.dll" }),
    $(if ($env:FFX_SDK) { Join-Path $env:FFX_SDK "signedbin/amd_fidelityfx_upscaler_dx12.dll" }),
    # Ray tracing on D3D12 needs DXC; without it wgpu uses FXC (no rays).
    $(if ($env:VULKAN_SDK) { Join-Path $env:VULKAN_SDK "Bin/dxcompiler.dll" })
) | Where-Object { $_ -and (Test-Path $_) }

function Test-Ours([string] $path) {
    # The bridge's log messages are in its binary; nothing else has them.
    return [System.Text.Encoding]::ASCII.GetString([System.IO.File]::ReadAllBytes($path)).Contains("na_bridge")
}

if (-not (Test-Path (Join-Path $Game "NieRAutomata.exe"))) { Write-Output "no NieRAutomata.exe in $Game"; exit 2 }
if ($Action -ne "status" -and (Get-Process -Name NieRAutomata -ErrorAction SilentlyContinue)) {
    Write-Output "the game is running; close it first"; exit 3
}
if ((Test-Path $dll) -and -not (Test-Ours $dll)) {
    Write-Output "$dll belongs to something else; leaving it alone"; exit 4
}

switch ($Action) {
    "install" {
        if (-not (Test-Path $built)) { Write-Output "$built not found; build it first"; exit 2 }
        Copy-Item $built $dll -Force
        # No BOM: the bridge reads this as plain UTF-8.
        if ($Pack -eq "") { $Pack = Join-Path $repo "pack" }
        $lines = @("# Written by tools\bridge.ps1.", "pack = $((Resolve-Path $Pack).Path)")
        if ($ShadowScale -gt 0) { $lines += "shadow_scale = $ShadowScale" }
        [System.IO.File]::WriteAllLines($cfg, $lines)
        if ($Dump) { New-Item -ItemType Directory -Force $dumps | Out-Null }
        foreach ($library in $vendor) { Copy-Item $library $Game -Force }
        # The mods the remaster ships (Photo Mode) and the modding guide, as
        # the installer puts them; the player's own mods and their order stay.
        $mods = Join-Path $Game "mods"
        New-Item -ItemType Directory -Force $mods | Out-Null
        Get-ChildItem (Join-Path $repo "mods") | Where-Object { $_.Name -ne "load_order.txt" -and -not $_.Name.StartsWith("_") } | ForEach-Object {
            Copy-Item $_.FullName $mods -Recurse -Force
        }
    }
    "uninstall" {
        foreach ($path in $dll, $log, $cfg, $settings) { if (Test-Path $path) { Remove-Item $path -Force -Confirm:$false } }
        if (Test-Path $dumps) { Remove-Item $dumps -Recurse -Force -Confirm:$false }
        foreach ($library in $vendor) {
            $there = Join-Path $Game (Split-Path $library -Leaf)
            if ((Test-Path $there) -and (Get-FileHash $there).Hash -eq (Get-FileHash $library).Hash) { Remove-Item $there -Force -Confirm:$false }
        }
    }
}

if (Test-Path $dll) {
    $current = (Test-Path $built) -and ((Get-FileHash $dll).Hash -eq (Get-FileHash $built).Hash)
    Write-Output ("installed: {0} ({1})" -f $dll, $(if ($current) { "same as the current build" } else { "differs from the current build" }))
} else {
    Write-Output "not installed"
}
foreach ($library in $vendor) {
    $there = Join-Path $Game (Split-Path $library -Leaf)
    Write-Output ("{0}: {1}" -f (Split-Path $library -Leaf), $(if (Test-Path $there) { "there" } else { "not there" }))
}
if (Test-Path $cfg) { Get-Content $cfg | Where-Object { $_ -notmatch '^#' } | ForEach-Object { Write-Output $_ } }
if (Test-Path $settings) { Write-Output ("settings: " + ((Get-Content $settings | Where-Object { $_ -notmatch '^#' -and $_.Trim() }) -join ", ")) }
Write-Output ("log: {0}; captures: {1}" -f $(if (Test-Path $log) { $log } else { "none" }), $(if (Test-Path $dumps) { $dumps } else { "off" }))
