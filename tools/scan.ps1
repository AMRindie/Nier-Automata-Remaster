# Sends commands to the bridge's memory scanner (crates/na_bridge/src/scan.rs)
# and prints its answer. Needs the game running with the bridge and a
# na_bridge_dump folder.
#
#   powershell -File tools\scan.ps1 "new f32 1"
#   powershell -File tools\scan.ps1 "is 0" "list 20"
[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory = $true, Position = 0, ValueFromRemainingArguments = $true)] [string[]] $Commands,
    [string] $Game = $(if ($env:NA_GAME) { $env:NA_GAME } else { "C:\Program Files (x86)\Steam\steamapps\common\NieRAutomata" }),
    [int] $TimeoutSeconds = 120
)

$dir = Join-Path $Game "na_bridge_dump"
if (-not (Test-Path $dir)) { throw "no $dir" }
$log = Join-Path $dir "scan.log"
$label = [guid]::NewGuid().ToString("N").Substring(0, 8)
$start = if (Test-Path $log) { (Get-Item $log).Length } else { 0 }
$text = (@("# $label") + $Commands) -join "`n"
[System.IO.File]::WriteAllText((Join-Path $dir "scan.request"), $text)

$deadline = (Get-Date).AddSeconds($TimeoutSeconds)
while ((Get-Date) -lt $deadline) {
    if (Test-Path $log) {
        $stream = [System.IO.File]::Open($log, 'Open', 'Read', 'ReadWrite')
        try {
            if ($stream.Length -gt $start) {
                $stream.Seek($start, 'Begin') | Out-Null
                $new = (New-Object System.IO.StreamReader($stream)).ReadToEnd()
                if ($new -match "== $label ==") {
                    $new.Substring(0, $new.IndexOf("== $label ==")).TrimEnd()
                    exit 0
                }
            }
        } finally { $stream.Close() }
    }
    Start-Sleep -Milliseconds 200
}
# (Never left for the next game to find at its start.)
Remove-Item (Join-Path $dir "scan.request") -ErrorAction SilentlyContinue
throw "no answer in $TimeoutSeconds s (is the game running with the bridge?)"
