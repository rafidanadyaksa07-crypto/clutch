# End-to-end check: records the fake game with the real recorder, measures usage, inspects the clips.
# Uses its own settings folder, so your real settings and clips are untouched.
param([string]$Work = "$env:TEMP\clutch-e2e", [string]$Codec = 'H264', [int]$Secs = 24, [string]$Kills = '9,10.5',
      [switch]$Fullscreen, [string]$Detector = 'KillFeed', [int]$SaveAt = 0, [switch]$Gsi,
      [string]$When = 'EveryKill', [string]$Rounds = '', [string]$Exe = 'fakegame')
$ErrorActionPreference = 'Stop'
$bin = "$PSScriptRoot\..\target\release"
New-Item -ItemType Directory -Force $Work | Out-Null
Get-ChildItem $Work -Filter 'clip*.bmp' | Remove-Item
$clips = "$Work\clips"; if (Test-Path $clips) { Remove-Item -Recurse -Force $clips }
Remove-Item "$Work\clutch.log" -ErrorAction Ignore
$env:CLUTCH_HOME = $Work
$env:CLUTCH_TEST_WINDOW = 'fakegame'  # keep recording if you click elsewhere
$cfg = @{ clip_dir = $clips; codec = $Codec; before_secs = 5; after_secs = 3; hotkey = 'Ctrl+Shift+F11'; hotkey_secs = 10; sound = $false; gsi_token = 'test-token'
    games = @(@{ name = 'Fake Game'; exe = $Exe; detector = $Detector; player = 'ShadowFox'; when = $When }) } | ConvertTo-Json -Depth 5
[IO.File]::WriteAllText("$Work\config.json", $cfg)

# The fake game can pose as another one, e.g. -Exe RainbowSix -Rounds '4:BANK,8:BANK' to test map reading.
Copy-Item "$bin\examples\fakegame.exe" "$Work\$Exe.exe" -Force
$rec = Start-Process "$bin\clutch.exe" '--tray' -PassThru
Start-Sleep 2
$idle0 = $rec.TotalProcessorTime; Start-Sleep 3; $rec.Refresh()
'idle:      CPU {0:n2}% of one core, {1:n0} MB private' -f (($rec.TotalProcessorTime - $idle0).TotalSeconds / 3 * 100), ($rec.PrivateMemorySize64 / 1MB)

$env:FAKE_ROUNDS = $Rounds
$gameArgs = @("$Secs", $Kills); if ($Fullscreen) { $gameArgs += 'fullscreen' }
$game = Start-Process "$Work\$Exe.exe" $gameArgs -PassThru -NoNewWindow -RedirectStandardOutput "$Work\game.txt"
Start-Sleep 5; $rec.Refresh()
$c0 = $rec.TotalProcessorTime; $t0 = Get-Date
$gpu = (Get-Counter "\GPU Engine(pid_$($rec.Id)_*)\Utilization Percentage" -SampleInterval 2 -MaxSamples 3 -ErrorAction SilentlyContinue).CounterSamples |
    Group-Object { $_.InstanceName -replace '.*luid_0x\w+_(0x\w+)_.*engtype_(.*)', '$2 (gpu $1)' } |
    ForEach-Object { '{0} {1:n1}%' -f $_.Name, (($_.Group | Measure-Object CookedValue -Sum).Sum / 3) }
if ($Gsi) {
    # What Counter-Strike 2 sends: a wrong token (ignored), the state on joining, then two kills.
    foreach ($m in @('wrong', 3), @('test-token', 3), @('test-token', 5)) {
        $body = '{"auth":{"token":"' + $m[0] + '"},"provider":{"steamid":"1"},"map":{"name":"de_dust2"},"player":{"steamid":"1","match_stats":{"kills":' + $m[1] + ',"deaths":0},"state":{"round_kills":2}}}'
        Invoke-WebRequest http://127.0.0.1:38917 -Method Post -Body $body -UseBasicParsing | Out-Null
    }
}
if ($SaveAt) { $wait = $SaveAt - ((Get-Date) - $game.StartTime).TotalSeconds; if ($wait -gt 0) { Start-Sleep $wait }; & "$bin\clutch.exe" --save }
while (((Get-Date) - $t0).TotalSeconds -lt 12) { Start-Sleep -Milliseconds 200 }
$rec.Refresh(); $el = ((Get-Date) - $t0).TotalSeconds
$cpu = ($rec.TotalProcessorTime - $c0).TotalSeconds / $el * 100
'recording: CPU {0:n1}% of one core = {1:n2}% of the PC, {2:n0} MB private' -f $cpu, ($cpu / [Environment]::ProcessorCount), ($rec.PrivateMemorySize64 / 1MB)
"GPU:       $(($gpu | Where-Object { $_ -notmatch ' 0\.0%' }) -join ', ')"
$game.WaitForExit(($Secs + 15) * 1000) | Out-Null
Start-Sleep 1
"map read:  $((Get-Content "$Work\status.json" -Raw | ConvertFrom-Json).map)"
& "$bin\clutch.exe" --quit
if (-not $rec.WaitForExit(10000)) { 'recorder did not quit in 10 s'; $rec.Kill() }
$rec.Refresh()
Get-Content "$Work\game.txt"; '--- log'; Get-Content "$Work\clutch.log"
$i = 0
Get-ChildItem $clips -Recurse -File -ErrorAction Ignore | ForEach-Object {
    "--- $($_.Name)  $([math]::Round($_.Length / 1MB, 1)) MB"
    & "$bin\examples\inspect.exe" $_.FullName 5 "$Work\clip$i.bmp"; $i++
}
