<#
  ready のすぐあとの --status が 0(使える)を返すか(デスクトップ版)。配らない・試験用
  ランチャーと同じく、状態ファイルを別のプロセスが読み続けている最中に起動する(Windows では読まれている最中の
  置き換えが断られ、以前は ready のあとも --status が 2「準備中」を返すことがあった)。
    powershell -File tools/ready_status_check.ps1 -Exe src-tauri/target/release/PackagingTool.exe -Rounds 3
  PACKAGING_TOOL_LOCAL_DIR(試験の置き場所)を決めてから動かす。
#>
param([Parameter(Mandatory)] [string]$Exe, [int]$Rounds = 3, [int]$ReadyTimeoutSec = 180)
$ErrorActionPreference = 'Stop'
$Exe = (Resolve-Path $Exe).Path
if (-not $env:PACKAGING_TOOL_LOCAL_DIR) { throw 'PACKAGING_TOOL_LOCAL_DIR を決めてください' }
$state = Join-Path $env:PACKAGING_TOOL_LOCAL_DIR 'runtime\state.json'
$bad = 0

# 状態ファイルを読み続ける(削除を共有しない開き方。PowerShell の Get-Content と同じ)
$reader = [PowerShell]::Create()
[void]$reader.AddScript({
    param($path)
    while ($true) {
        try { $f = [IO.File]::Open($path, 'Open', 'Read', 'Read'); Start-Sleep -Milliseconds 3; $f.Close() } catch { }
        Start-Sleep -Milliseconds 1
    }
}).AddArgument($state)
$handle = $reader.BeginInvoke()

for ($i = 1; $i -le $Rounds; $i++) {
    $info = New-Object System.Diagnostics.ProcessStartInfo
    $info.FileName = $Exe
    $info.Arguments = '--launcher-protocol 1'
    $info.UseShellExecute = $false
    $info.RedirectStandardOutput = $true
    $info.StandardOutputEncoding = [Text.Encoding]::UTF8
    $p = [Diagnostics.Process]::Start($info)
    $deadline = (Get-Date).AddSeconds($ReadyTimeoutSec)
    $ready = $false
    while ((Get-Date) -lt $deadline) {
        $line = $p.StandardOutput.ReadLine()
        if ($null -eq $line) { break }
        try { $e = $line | ConvertFrom-Json } catch { continue }
        if ($e.event -eq 'ready') { $ready = $true; break }
        if ($e.event -eq 'error') { break }
    }
    if (-not $ready) { Write-Host "[NG] $i 回目: ready が来ない"; $bad++ }
    else {
        $out = & $Exe --status 2>$null
        $code = $LASTEXITCODE
        if ($code -eq 0) { Write-Host "[OK] $i 回目: ready のすぐあとの --status は 0" }
        else { Write-Host "[NG] $i 回目: ready のすぐあとの --status が $code ($out)"; $bad++ }
    }
    & $Exe --stop --force | Out-Null
    if (-not $p.WaitForExit(60000)) { $p.Kill() }
    Start-Sleep -Seconds 2
}
$reader.Stop(); $reader.Dispose()
if ($bad) { Write-Host "結果: NG ($bad)"; exit 1 }
Write-Host '結果: OK'; exit 0
