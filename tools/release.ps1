# Builds the installer to give to others:
# target\release\NieRAutomata-Remaster-Setup-<version>.exe
#
#   $env:DLSS_SDK = "..."; $env:FFX_SDK = "..."; $env:VULKAN_SDK = "..."
#   powershell -File tools\release.ps1
#
# As `cargo build --release` and na_pack_installer do, but with this machine's
# folders (and with them the user's name) kept out of the binaries: Rust and
# the linker write source and symbol paths into what they make.
$ErrorActionPreference = "Stop"
$repo = Split-Path $PSScriptRoot -Parent
foreach ($sdk in "DLSS_SDK", "FFX_SDK", "VULKAN_SDK") {
    if (-not [Environment]::GetEnvironmentVariable($sdk)) { Write-Output "set $sdk to where that SDK is"; exit 2 }
}
$cargo = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE ".cargo" }
$rustup = if ($env:RUSTUP_HOME) { $env:RUSTUP_HOME } else { Join-Path $env:USERPROFILE ".rustup" }
# (The separator lets the flags hold spaces.)
$env:CARGO_ENCODED_RUSTFLAGS = @(
    "--remap-path-prefix=$repo=remaster",
    "--remap-path-prefix=$cargo=cargo",
    "--remap-path-prefix=$rustup=rustup",
    "-Clink-arg=/PDBALTPATH:%_PDB%"
) -join [char] 0x1f
# The same for the C++ among the crates (Luau): its asserts hold file names.
$env:CC_SHELL_ESCAPED_FLAGS = "1"
$env:CXXFLAGS = "'/d1trimfile:$cargo\'"
$env:CFLAGS = $env:CXXFLAGS
$env:NA_RELEASE = "1"
Push-Location $repo
try {
    # (Its build script doesn't notice changed C++ flags.)
    cargo clean --release --locked -p mlua-sys
    cargo build --release --locked -p na_bridge -p na_installer
    if ($LASTEXITCODE) { exit $LASTEXITCODE }
    & target\release\na_pack_installer.exe
    if ($LASTEXITCODE) { exit $LASTEXITCODE }
} finally { Pop-Location }

# Nothing of this machine's may be in what was made.
$found = $false
foreach ($file in "na_bridge.dll", "na_installer.exe") {
    $text = [System.Text.Encoding]::GetEncoding(28591).GetString([System.IO.File]::ReadAllBytes((Join-Path $repo "target\release\$file")))
    foreach ($word in $env:USERNAME, $repo, $repo.Replace("\", "/"), $env:USERPROFILE) {
        $wide = -join ($word.ToCharArray() | ForEach-Object { "$_`0" })
        if ($text.IndexOf($word, [StringComparison]::OrdinalIgnoreCase) -ge 0 -or $text.IndexOf($wide, [StringComparison]::OrdinalIgnoreCase) -ge 0) {
            Write-Output "${file} has this machine's '$word' in it"; $found = $true
        }
    }
}
if ($found) { exit 1 }
Write-Output "no paths of this machine in the binaries"
