# Puts a downloaded release in place (the launcher's Update button starts it,
# from a copy in .update, after checking the zip's SHA-256): waits for the
# launcher to close, copies every file of the unpacked release over the
# folder, and opens the launcher again. Files the release does not have
# (settings, the game folder, the shortcut) are left alone. What happened is
# in .update\log.txt.
param(
    [Parameter(Mandatory)] [string]$Root,
    [Parameter(Mandatory)] [string]$From,
    [int]$WaitPid = 0
)
$ErrorActionPreference = 'Continue'
$updateDir = Join-Path $Root '.update'
$log = Join-Path $updateDir 'log.txt'
function Write-Log([string]$text) { "$(Get-Date -Format s) $text" | Add-Content -LiteralPath $log }

if ($WaitPid) {
    try { Wait-Process -Id $WaitPid -Timeout 60 -ErrorAction Stop } catch {}
}
Start-Sleep -Milliseconds 500
Write-Log "copying $From over $Root"

$From = $From.TrimEnd('\')
$failed = @()
$copied = 0
foreach ($file in Get-ChildItem -LiteralPath $From -Recurse -File) {
    $relative = $file.FullName.Substring($From.Length + 1)
    $dest = Join-Path $Root $relative
    New-Item -ItemType Directory -Force -Path (Split-Path $dest -Parent) | Out-Null
    $done = $false
    for ($try = 0; $try -lt 20 -and -not $done; $try++) {
        try {
            Copy-Item -LiteralPath $file.FullName -Destination $dest -Force -ErrorAction Stop
            $done = $true
        } catch {
            Start-Sleep -Milliseconds 500
        }
    }
    if ($done) { $copied++ } else { $failed += $relative }
}
Write-Log "$copied files copied, $($failed.Count) not: $($failed -join ', ')"

if ($failed.Count -eq 0) {
    Remove-Item -LiteralPath (Join-Path $updateDir 'new') -Recurse -Force -ErrorAction SilentlyContinue
    Get-ChildItem -LiteralPath $updateDir -Filter '*.zip' | Remove-Item -Force -ErrorAction SilentlyContinue
} elseif ($env:BIGCHEESE_UPDATE_TEST -ne '1') {
    Add-Type -AssemblyName System.Windows.Forms
    [void][System.Windows.Forms.MessageBox]::Show(
        "The update could not replace $($failed.Count) file(s), for example $($failed[0]). Close the game and anything using this folder, then extract the zip in $updateDir by hand.",
        'VIctory-BigCheese update')
}

$launcher = Join-Path $Root 'BigCheese-Launcher.cmd'
if ($env:BIGCHEESE_UPDATE_TEST -ne '1' -and (Test-Path -LiteralPath $launcher)) {
    Start-Process -FilePath $launcher -WorkingDirectory $Root
}
