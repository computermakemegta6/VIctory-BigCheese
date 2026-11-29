# VIctory-BigCheese launcher: page 1 the game folder, page 2 the options and
# Play. It only picks one of the .cmd launchers next to it and sets a few
# settings for that run; everything else is theirs, so the crash report and
# the log still show in the black window. Started by BigCheese-Launcher.cmd.
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Windows.Forms
Add-Type -AssemblyName System.Drawing
[System.Windows.Forms.Application]::EnableVisualStyles()

$here = $PSScriptRoot
$root = Split-Path $here -Parent
$exeName = 'game_scarlett_master.exe'
$settingsFile = Join-Path $here 'settings.txt'
$folderFile = Join-Path $root 'game-folder.txt'

# The zip's names, or the play folder's.
function Find-Launcher([string[]]$names) {
    foreach ($dir in (Join-Path $root 'Other-Launchers'), $root) {
        foreach ($n in $names) { $p = Join-Path $dir $n; if (Test-Path $p) { return $p } }
    }
    return $null
}
$normalCmd = Find-Launcher @('Play.cmd', 'Play-BigCheese-AMD.cmd')
$smallCmd = Find-Launcher @('Play-16GB-RAM.cmd', 'Play-BigCheese-AMD-16GB-RAM.cmd')
$smallRtCmd = Find-Launcher @('Play-16GB-RAM-RayTracing.cmd')

# ------------------------------------------------------------ settings
$ramGb = 16
try { $ramGb = [math]::Round((Get-CimInstance Win32_ComputerSystem).TotalPhysicalMemory / 1GB) } catch {}
$settings = @{ rt = '0'; ram16 = $(if ($ramGb -le 24) { '1' } else { '0' }); vram8 = '0'; lossless = '0'; console = 'series-x' }
if (Test-Path $settingsFile) {
    foreach ($line in Get-Content $settingsFile) {
        if ($line -match '^(\w+)=(.*)$') { $settings[$Matches[1]] = $Matches[2].Trim() }
    }
}
function Save-Settings {
    $settings.GetEnumerator() | Sort-Object Name | ForEach-Object { "$($_.Name)=$($_.Value)" } |
        Set-Content -Path $settingsFile -Encoding ASCII
}

$gameDir = ''
if (Test-Path $folderFile) { $gameDir = ((Get-Content $folderFile -TotalCount 1) -as [string]).Trim() }
function Test-GameDir([string]$dir) {
    # (Join-Path throws for a drive that is not there, an unplugged one.)
    try { return $dir -and [IO.File]::Exists([IO.Path]::Combine($dir, $exeName)) } catch { return $false }
}

# The data folder the launcher uses (its VICTORY_DATA_DIR line).
function Get-SavesDir {
    $dir = $null
    $cmd = $(if ($smallCmd) { $smallCmd } else { $normalCmd })
    if ($cmd) {
        $line = Select-String -Path $cmd -Pattern 'set "VICTORY_DATA_DIR=([^"]+)"' | Select-Object -First 1
        if ($line) { $dir = [Environment]::ExpandEnvironmentVariables($line.Matches[0].Groups[1].Value) }
    }
    if ($env:VICTORY_DATA_DIR) { $dir = $env:VICTORY_DATA_DIR }
    if (-not $dir) { $dir = Join-Path $env:LOCALAPPDATA 'victory\data' }
    return $dir
}

# ------------------------------------------------------------ look
$scale = 1.5
$cheese = [System.Drawing.Color]::FromArgb(181, 230, 85)
$ink = [System.Drawing.Color]::FromArgb(20, 20, 20)
$shade = [System.Drawing.Color]::FromArgb(185, 16, 14, 12)
$titleFont = New-Object System.Drawing.Font('Segoe UI', 16, [System.Drawing.FontStyle]::Bold)
$font = New-Object System.Drawing.Font('Segoe UI', 10)
$bold = New-Object System.Drawing.Font('Segoe UI', 10, [System.Drawing.FontStyle]::Bold)
$small = New-Object System.Drawing.Font('Segoe UI', 8.5)

$form = New-Object System.Windows.Forms.Form
$form.Text = 'VIctory-BigCheese'
$form.FormBorderStyle = 'FixedSingle'
$form.MaximizeBox = $false
$form.StartPosition = 'CenterScreen'
$form.ClientSize = New-Object System.Drawing.Size([int](280 * $scale), [int](540 * $scale))
$form.BackColor = [System.Drawing.Color]::Black
$iconFile = Join-Path $here 'the_big_cheese.ico'
if (Test-Path $iconFile) { try { $form.Icon = New-Object System.Drawing.Icon($iconFile) } catch {} }

# A shortcut with the cheese icon next to BigCheese-Launcher.cmd (a .cmd file
# cannot have an icon of its own), made again at each start so it follows the
# folder if it moves.
$launcherCmd = Join-Path $root 'BigCheese-Launcher.cmd'
if ((Test-Path $launcherCmd) -and (Test-Path $iconFile) -and -not $env:BIGCHEESE_LAUNCHER_SHOT) {
    try {
        $link = (New-Object -ComObject WScript.Shell).CreateShortcut((Join-Path $root 'VIctory-BigCheese.lnk'))
        $link.TargetPath = $launcherCmd
        $link.WorkingDirectory = $root
        $link.IconLocation = "$iconFile,0"
        $link.WindowStyle = 7
        $link.Description = 'VIctory-BigCheese launcher'
        $link.Save()
    } catch {}
}

$picture = Join-Path $here 'the_big_cheese.png'
if (Test-Path $picture) {
    $form.BackgroundImage = [System.Drawing.Image]::FromFile($picture)
    $form.BackgroundImageLayout = 'Stretch'
}
$W = $form.ClientSize.Width

function New-Panel([int]$y, [int]$h) {
    $p = New-Object System.Windows.Forms.Panel
    $p.SetBounds(12, $y, $W - 24, $h)
    $p.BackColor = $shade
    $form.Controls.Add($p)
    return $p
}
function New-Label($parent, [string]$text, [int]$x, [int]$y, [int]$w, [int]$h, $f, $color) {
    $l = New-Object System.Windows.Forms.Label
    $l.Text = $text
    $l.SetBounds($x, $y, $w, $h)
    $l.Font = $f
    $l.ForeColor = $color
    $l.BackColor = [System.Drawing.Color]::Transparent
    $parent.Controls.Add($l)
    return $l
}
function New-Button($parent, [string]$text, [int]$x, [int]$y, [int]$w, [int]$h, [bool]$main) {
    $b = New-Object System.Windows.Forms.Button
    $b.Text = $text
    $b.SetBounds($x, $y, $w, $h)
    $b.FlatStyle = 'Flat'
    $b.Font = $bold
    $b.Cursor = [System.Windows.Forms.Cursors]::Hand
    if ($main) {
        $b.BackColor = $cheese; $b.ForeColor = $ink; $b.FlatAppearance.BorderSize = 0
    } else {
        $b.BackColor = [System.Drawing.Color]::FromArgb(45, 40, 36); $b.ForeColor = [System.Drawing.Color]::White
        $b.FlatAppearance.BorderColor = $cheese
    }
    $parent.Controls.Add($b)
    return $b
}
function New-Check($parent, [string]$text, [string]$note, [int]$y, [bool]$on) {
    $c = New-Object System.Windows.Forms.CheckBox
    $c.Text = $text
    $c.Checked = $on
    $c.SetBounds(14, $y, $parent.Width - 28, 24)
    $c.Font = $bold
    $c.ForeColor = [System.Drawing.Color]::White
    $c.BackColor = [System.Drawing.Color]::Transparent
    $c.Cursor = [System.Windows.Forms.Cursors]::Hand
    $parent.Controls.Add($c)
    if ($note) { $c.Tag = New-Label $parent $note 34 ($y + 23) ($parent.Width - 48) 20 $small ([System.Drawing.Color]::Gainsboro) }
    return $c
}

$title = New-Panel 12 46
[void](New-Label $title 'VIctory-BigCheese' 0 6 $title.Width 34 $titleFont $cheese)
$title.Controls[0].TextAlign = 'MiddleCenter'

# ------------------------------------------------------------ updates
# A release's zip has version.txt (its tag) next to BigCheese-Launcher.cmd.
# With it the launcher asks GitHub for the newest release, in the
# background; a newer one shows a bar with an Update button. Update
# downloads the release's zip, checks its SHA-256 against the one GitHub
# lists, unpacks it into .update and starts launcher\apply-update.ps1,
# which copies it over this folder once the launcher has closed (the
# settings, the game folder and the saves are not in the zip and stay).
# Without version.txt (a play or build folder) nothing is asked.
# Test builds (the "Test builds" tick, settings.txt updates=amd): instead of
# the numbered releases, the pre-release amd-latest, which GitHub Actions
# makes again at every push to the amd branch (.github/workflows/
# amd-build.yml); its zip's version.txt is amd-<commit>, and a build of
# another commit is offered (also in a folder without version.txt).
# BIGCHEESE_UPDATE_FEED: a release's JSON file instead of GitHub's (tests);
# BIGCHEESE_UPDATE_TEST=1: no questions, and the launcher is not started again.
$versionFile = Join-Path $root 'version.txt'
$updateDir = Join-Path $root '.update'
$zipName = 'VIctory-BigCheese-win64.zip'
$releases = 'https://api.github.com/repos/computermakemegta6/VIctory-BigCheese/releases'
$testing = $env:BIGCHEESE_UPDATE_TEST -eq '1'
function Get-Have { if (Test-Path -LiteralPath $versionFile) { ((Get-Content -LiteralPath $versionFile -TotalCount 1) -as [string]).Trim() } else { '' } }
if (-not $settings.updates) { $settings.updates = $(if ((Get-Have) -like 'amd-*') { 'amd' } else { 'releases' }) }
function Get-Feed {
    if ($env:BIGCHEESE_UPDATE_FEED) { return $env:BIGCHEESE_UPDATE_FEED }
    if ($settings.updates -eq 'amd') { return "$releases/tags/amd-latest" }
    return "$releases/latest"
}
$updateState = [hashtable]::Synchronized(@{ phase = 'idle' })

function ConvertTo-Version([string]$tag) {
    $v = $null
    $parts = @(($tag.Trim() -replace '^v', '') -split '\.')
    while ($parts.Count -lt 3) { $parts += '0' }
    if ([version]::TryParse(($parts[0..2] -join '.'), [ref]$v)) { return $v }
    return $null
}

function Start-Background([scriptblock]$work, $arg) {
    $ps = [PowerShell]::Create()
    [void]$ps.AddScript($work).AddArgument($updateState).AddArgument($arg)
    [void]$ps.BeginInvoke()
}

$checkWork = {
    param($s, $feed)
    try {
        [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
        if ($feed -match '^https?://') {
            $json = Invoke-RestMethod -Uri $feed -TimeoutSec 15 -Headers @{ 'User-Agent' = 'VIctory-BigCheese-launcher'; Accept = 'application/vnd.github+json' }
        } else {
            $json = Get-Content -LiteralPath $feed -Raw | ConvertFrom-Json
        }
        $asset = @($json.assets | Where-Object { $_.name -eq 'VIctory-BigCheese-win64.zip' })[0]
        if (-not $asset) { throw 'the newest release has no VIctory-BigCheese-win64.zip' }
        $s.tag = [string]$json.tag_name
        $s.commit = [string]$json.target_commitish
        $s.url = [string]$asset.browser_download_url
        $s.digest = [string]$asset.digest
        $s.size = [long]$asset.size
        $s.phase = 'checked'
    } catch {
        $s.error = $_.Exception.Message
        $s.phase = 'check-failed'
    }
}

$downloadWork = {
    param($s, $a)
    try {
        [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
        New-Item -ItemType Directory -Force -Path $a.dir | Out-Null
        $request = [Net.WebRequest]::Create($a.url)
        if ($request -is [Net.HttpWebRequest]) { $request.UserAgent = 'VIctory-BigCheese-launcher' }
        $response = $request.GetResponse()
        $in = $response.GetResponseStream()
        $out = [IO.File]::Create($a.zip)
        try {
            $buffer = New-Object byte[] (1MB)
            $got = 0L
            while (($n = $in.Read($buffer, 0, $buffer.Length)) -gt 0) {
                $out.Write($buffer, 0, $n)
                $got += $n
                $s.got = $got
            }
        } finally { $out.Close(); $in.Close(); $response.Close() }
        $s.phase = 'verifying'
        $sha = [Security.Cryptography.SHA256]::Create()
        $stream = [IO.File]::OpenRead($a.zip)
        try { $hash = ([BitConverter]::ToString($sha.ComputeHash($stream)) -replace '-', '').ToLowerInvariant() } finally { $stream.Close() }
        if ("sha256:$hash" -ne $a.digest.ToLowerInvariant()) { throw "the download's SHA-256 is $hash, not the one GitHub lists ($($a.digest))" }
        $s.phase = 'unpacking'
        if (Test-Path -LiteralPath $a.new) { Remove-Item -LiteralPath $a.new -Recurse -Force }
        Add-Type -AssemblyName System.IO.Compression.FileSystem
        [IO.Compression.ZipFile]::ExtractToDirectory($a.zip, $a.new)
        $top = Get-ChildItem -LiteralPath $a.new -Recurse -Filter 'BigCheese-Launcher.cmd' | Select-Object -First 1
        if (-not $top) { throw 'the zip has no BigCheese-Launcher.cmd' }
        if (-not (Test-Path -LiteralPath (Join-Path $top.DirectoryName 'launcher\apply-update.ps1'))) { throw 'the zip has no launcher\apply-update.ps1' }
        $s.from = $top.DirectoryName
        $s.phase = 'ready'
    } catch {
        $s.error = $_.Exception.Message
        $s.phase = 'failed'
    }
}

$updateBar = New-Panel 66 54
$updateBar.Visible = $false
$updateText = New-Label $updateBar '' 10 6 ($updateBar.Width - 120) 42 $small ([System.Drawing.Color]::White)
$updateButton = New-Button $updateBar 'Update' ($updateBar.Width - 104) 10 94 34 $true

function Start-Update {
    if (Get-Process -Name 'victory*' -ErrorAction SilentlyContinue) {
        $updateText.Text = 'Close the game first, then press Update.'
        return
    }
    $mb = [math]::Round($updateState.size / 1MB)
    if (-not $testing) {
        $answer = [System.Windows.Forms.MessageBox]::Show($form,
            "Download VIctory-BigCheese $($updateState.name) ($mb MB) from GitHub and put it in this folder?`n`nYour settings, game folder and saves stay. The launcher closes and opens again when it is done.",
            'Update', 'YesNo', 'Question')
        if ($answer -ne 'Yes') { return }
    }
    $updateButton.Enabled = $false
    $updateState.got = 0L
    $updateState.phase = 'downloading'
    Start-Background $downloadWork @{
        url = $updateState.url; digest = $updateState.digest; dir = $updateDir
        zip = (Join-Path $updateDir $zipName); new = (Join-Path $updateDir 'new')
    }
}
$updateButton.Add_Click({ Start-Update })

function Complete-Update {
    # The updater runs from its own copy: the one in launcher\ is replaced.
    $script = Join-Path $updateDir 'apply-update.ps1'
    Copy-Item -LiteralPath (Join-Path $updateState.from 'launcher\apply-update.ps1') -Destination $script -Force
    $arguments = "-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File `"$script`" -Root `"$($root.TrimEnd('\'))`" -From `"$($updateState.from)`" -WaitPid $PID"
    Start-Process -FilePath 'powershell.exe' -ArgumentList $arguments -WindowStyle Hidden
    $form.Close()
}

$updateTimer = New-Object System.Windows.Forms.Timer
$updateTimer.Interval = 250
$updateTimer.Add_Tick({
    switch ($updateState.phase) {
        'checked' {
            $updateState.phase = 'shown'
            $haveText = Get-Have
            if ($updateState.tag -eq 'amd-latest') {
                # A test build: any other commit than the one here.
                $commit = $updateState.commit
                $updateState.name = "test build $($commit.Substring(0, [math]::Min(7, $commit.Length)))"
                $newer = $commit -match '^[0-9a-f]{40}$' -and $haveText -ne "amd-$commit"
            } else {
                # A release: a higher number, or any release over a test build.
                $updateState.name = $updateState.tag
                $have = ConvertTo-Version $haveText
                $new = ConvertTo-Version $updateState.tag
                $newer = $new -and $(if ($have) { $new -gt $have } else { $haveText -like 'amd-*' })
            }
            $shown = $(if ($haveText -like 'amd-*') { "test build $($haveText.Substring(4, [math]::Min(7, $haveText.Length - 4)))" } elseif ($haveText) { $haveText } else { 'a build of your own' })
            if ($newer -and $updateState.digest -match '^sha256:[0-9a-fA-F]{64}$') {
                $updateText.Text = "VIctory-BigCheese $($updateState.name) is out (you have $shown)."
                $updateText.ForeColor = $cheese
                $updateBar.Visible = $true
                if ($testing) { Start-Update }
            } else {
                $updateTimer.Stop()
                if ($testing) { $form.Close() }
            }
        }
        'check-failed' {
            $updateTimer.Stop()
            if ($testing) { $form.Close() }
        }
        'downloading' {
            $updateText.Text = 'Downloading {0}: {1:N0} of {2:N0} MB' -f $updateState.name, ($updateState.got / 1MB), ($updateState.size / 1MB)
        }
        'verifying' { $updateText.Text = 'Checking the download...' }
        'unpacking' { $updateText.Text = 'Unpacking...' }
        'ready' {
            $updateState.phase = 'applying'
            $updateText.Text = 'Putting the new files in; the launcher opens again.'
            Complete-Update
        }
        'failed' {
            $updateState.phase = 'shown'
            $updateText.Text = "The update did not work: $($updateState.error)"
            $updateText.ForeColor = [System.Drawing.Color]::FromArgb(255, 170, 150)
            $updateButton.Enabled = $true
            if ($testing) { $form.Close() }
        }
    }
})
function Start-Check {
    if ($env:BIGCHEESE_LAUNCHER_SHOT) { return }
    # Not while an update is being fetched or put in place.
    if ($updateState.phase -in 'downloading', 'verifying', 'unpacking', 'ready', 'applying') { return }
    $updateBar.Visible = $false
    $updateButton.Enabled = $true
    if ($settings.updates -ne 'amd' -and -not (Test-Path -LiteralPath $versionFile)) {
        $updateTimer.Stop()
        $updateState.phase = 'idle'
        return
    }
    $updateState.phase = 'checking'
    Start-Background $checkWork (Get-Feed)
    $updateTimer.Start()
}
Start-Check

# ------------------------------------------------------------ page 1: game folder
$page1 = New-Panel ($form.ClientSize.Height - 232) 220
[void](New-Label $page1 'Game folder' 14 12 200 22 $bold $cheese)
[void](New-Label $page1 "The folder with $exeName in it." 14 34 ($page1.Width - 28) 20 $small ([System.Drawing.Color]::Gainsboro))
$folderBox = New-Object System.Windows.Forms.TextBox
$folderBox.SetBounds(14, 60, $page1.Width - 28, 24)
$folderBox.Font = $font
$folderBox.Text = $gameDir
$page1.Controls.Add($folderBox)
$folderState = New-Label $page1 '' 14 90 ($page1.Width - 28) 40 $small ([System.Drawing.Color]::White)
$browse = New-Button $page1 'Browse...' 14 140 120 34 $false
$next = New-Button $page1 'Next' ($page1.Width - 134) 140 120 34 $true
# Updates from every change on the amd branch instead of the numbered
# releases (see "updates" above).
$testBuilds = New-Check $page1 'Test builds (every change on the amd branch)' '' 184 ($settings.updates -eq 'amd')
$testBuilds.Add_CheckedChanged({
    $settings.updates = $(if ($testBuilds.Checked) { 'amd' } else { 'releases' })
    Save-Settings
    Start-Check
})

function Update-Folder {
    $dir = $folderBox.Text.Trim().Trim('"')
    if (Test-GameDir $dir) {
        $folderState.Text = 'Found the game.'
        $folderState.ForeColor = $cheese
        $next.Enabled = $true
    } else {
        $folderState.Text = $(if ($dir) { "There is no $exeName in this folder." } else { 'Choose the folder with Browse.' })
        $folderState.ForeColor = [System.Drawing.Color]::FromArgb(255, 170, 150)
        $next.Enabled = $false
    }
}
$folderBox.Add_TextChanged({ Update-Folder })
$browse.Add_Click({
    $d = New-Object System.Windows.Forms.FolderBrowserDialog
    $d.Description = "Choose your game folder (the folder with $exeName)"
    $d.ShowNewFolderButton = $false
    if ($folderBox.Text -and (Test-Path -LiteralPath $folderBox.Text)) { $d.SelectedPath = $folderBox.Text }
    if ($d.ShowDialog($form) -eq 'OK') { $folderBox.Text = $d.SelectedPath }
})

# ------------------------------------------------------------ page 2: options
$page2 = New-Panel ($form.ClientSize.Height - 442) 430
$page2.Visible = $false
[void](New-Label $page2 'Options' 14 10 200 22 $bold $cheese)
$rt = New-Check $page2 'Ray tracing' 'Reflections and shadows traced; about half the fps in busy streets.' 38 ($settings.rt -eq '1')
$ram16 = New-Check $page2 '16 GB of RAM' 'Memory settings for a PC with 16 GB of RAM.' 88 ($settings.ram16 -eq '1')
$vram8 = New-Check $page2 '8 GB graphics card' 'Card memory sized for 8 GB (a first guess, not measured).' 138 ($settings.vram8 -eq '1')
# For frame generation from outside the game: the Lossless Scaling app (paid,
# on Steam), AMD Fluid Motion Frames or NVIDIA Smooth Motion (in the
# driver). The window borderless and the size of the monitor, and our FSR
# frame generation out of the run, so that two frame generators never run
# one over the other. README.txt and docs\lossless-scaling.md.
$lossless = New-Check $page2 'Lossless Scaling / AFMF' 'Their frame gen, not ours: Lossless Scaling (Steam app) or AFMF.' 188 ($settings.lossless -eq '1')
[void](New-Label $page2 'Console' 14 240 200 22 $bold $cheese)
$seriesX = New-Object System.Windows.Forms.RadioButton
$seriesX.Text = 'Series X (recommended)'
$seriesX.SetBounds(14, 264, $page2.Width - 28, 24)
$seriesS = New-Object System.Windows.Forms.RadioButton
$seriesS.Text = 'Series S (less detail, less memory, more tree flicker)'
$seriesS.SetBounds(14, 290, $page2.Width - 28, 24)
foreach ($r in $seriesX, $seriesS) {
    $r.Font = $bold; $r.ForeColor = [System.Drawing.Color]::White
    $r.BackColor = [System.Drawing.Color]::Transparent; $r.Cursor = [System.Windows.Forms.Cursors]::Hand
    $page2.Controls.Add($r)
}
if ($settings.console -eq 'series-s') { $seriesS.Checked = $true } else { $seriesX.Checked = $true }

# Ray tracing with Series X on 16 GB of RAM ran the PC out of memory 40 s
# after the start (29 Nov 2026: Windows' whole commit, RAM and page file,
# used up); with Series S it played. So with both ticked it is off.
$rtNote = $rt.Tag.Text
function Update-RayTracing {
    if ($ram16.Checked -and $seriesX.Checked) {
        $rt.Checked = $false
        $rt.Enabled = $false
        $rt.Tag.Text = 'Not with Series X on 16 GB of RAM (runs out of memory).'
        $rt.Tag.ForeColor = [System.Drawing.Color]::FromArgb(255, 170, 150)
    } else {
        $rt.Enabled = $true
        $rt.Tag.Text = if ($ram16.Checked -and $rt.Checked) { '16 GB RT mode runs with frame generation off.' } else { $rtNote }
        $rt.Tag.ForeColor = [System.Drawing.Color]::Gainsboro
    }
}
$rt.Add_CheckedChanged({ Update-RayTracing })
$ram16.Add_CheckedChanged({ Update-RayTracing })
$seriesX.Add_CheckedChanged({ Update-RayTracing })
Update-RayTracing
$saves = New-Button $page2 'Open saves folder' 14 330 ($page2.Width - 28) 32 $false
$back = New-Button $page2 'Back' 14 372 110 44 $false
$play = New-Button $page2 'PLAY' 134 372 ($page2.Width - 148) 44 $true
$play.Font = $titleFont

$next.Add_Click({ $page1.Visible = $false; $page2.Visible = $true })
$back.Add_Click({ $page2.Visible = $false; $page1.Visible = $true })

$saves.Add_Click({
    $data = Get-SavesDir
    $dir = Join-Path $data '7952987A\saves'
    if (-not (Test-Path -LiteralPath $dir)) { $dir = $data }
    if (Test-Path -LiteralPath $dir) {
        Start-Process explorer.exe -ArgumentList "`"$dir`""
    } else {
        [void][System.Windows.Forms.MessageBox]::Show($form, "No saves yet. They will be in:`n$data\7952987A\saves", 'Saves')
    }
})

$play.Add_Click({
    $dir = $folderBox.Text.Trim().Trim('"').TrimEnd('\')
    $cmd = if ($ram16.Checked -and $rt.Checked -and $smallRtCmd) {
        $smallRtCmd
    } elseif ($ram16.Checked) {
        $smallCmd
    } else {
        $normalCmd
    }
    if (-not $cmd) {
        [void][System.Windows.Forms.MessageBox]::Show($form, "The .cmd launchers are missing from the Other-Launchers folder. Extract the whole zip again.", 'VIctory-BigCheese')
        return
    }
    $settings.rt = $(if ($rt.Checked) { '1' } else { '0' })
    $settings.ram16 = $(if ($ram16.Checked) { '1' } else { '0' })
    $settings.vram8 = $(if ($vram8.Checked) { '1' } else { '0' })
    $settings.console = $(if ($seriesS.Checked) { 'series-s' } else { 'series-x' })
    $settings.lossless = $(if ($lossless.Checked) { '1' } else { '0' })
    Save-Settings

    # Only for the run started here (the .cmd launchers keep settings set before them).
    $env:VICTORY_CONSOLE = $settings.console
    if ($rt.Checked) { $env:VICTORY_BVH_BUILDER = '1' } else { Remove-Item Env:VICTORY_BVH_BUILDER -ErrorAction SilentlyContinue }
    if ($lossless.Checked) {
        $env:VICTORY_WINDOW = 'borderless'; $env:VICTORY_FIDELITYFX_FRAMEGEN = '0'
    } else {
        Remove-Item Env:VICTORY_WINDOW, Env:VICTORY_FIDELITYFX_FRAMEGEN -ErrorAction SilentlyContinue
    }
    $card8 = @{
        VICTORY_WINDOWS_BAR_MB = '2048'; VICTORY_CARD_BUFFERS_MB = '1024'; VICTORY_INPLACE_MB = '512'
        VICTORY_CARD_ROOM_FOR_TARGETS_MB = '1536'; VICTORY_WINDOW_CARD_PERCENT = '80'
    }
    foreach ($k in $card8.Keys) {
        if ($vram8.Checked) { Set-Item "Env:$k" $card8[$k] } else { Remove-Item "Env:$k" -ErrorAction SilentlyContinue }
    }
    Start-Process -FilePath $env:ComSpec -ArgumentList "/c `"`"$cmd`" `"$dir`"`"" -WorkingDirectory $root
    $form.Close()
})

Update-Folder
if ($env:BIGCHEESE_LAUNCHER_SHOT) {
    # Test only: pictures of both pages instead of the window.
    $form.Add_Shown({
        foreach ($p in 1, 2) {
            $page1.Visible = ($p -eq 1); $page2.Visible = ($p -eq 2); $form.Refresh()
            $bmp = New-Object System.Drawing.Bitmap($form.Width, $form.Height)
            $form.DrawToBitmap($bmp, (New-Object System.Drawing.Rectangle(0, 0, $form.Width, $form.Height)))
            $bmp.Save("$($env:BIGCHEESE_LAUNCHER_SHOT)-page$p.png"); $bmp.Dispose()
        }
        $form.Close()
    })
}
[void]$form.ShowDialog()
