<#
.SYNOPSIS
  連携契約 v1 の契約確認スクリプト (docs/連携契約_v1.md §9)

.DESCRIPTION
  ツールの EXE を契約どおりに起動・確認・停止し、契約に合っているかを確かめる。
  追加インストールなしの Windows (Windows PowerShell 5.1) で動く書き方にしてある。

  確かめる項目 (契約 §9):
    両モードの起動 / ready の形 / URL と health の一致 / 2つ目の起動 / 別モードの起動 /
    処理中の --stop が3 / --force / 標準出力を閉じてもツールが生きている /
    デスクトップ版が待ち受けない / 停止後にプロセスが残らない

.PARAMETER Exe
  ツールの EXE。

.PARAMETER ExeArgs
  EXE の前に付ける引数 (試験用の偽ツールを python で動かすとき: -Exe python -ExeArgs fake_tool.py,...)。

.PARAMETER AppId
  連携契約 §1 の app_id。

.PARAMETER Modes
  確かめるモード (desktop, browser)。片方しか持たないツールは片方だけ渡す。

  「処理中の --stop が3」「--force」は、環境変数 LAUNCHER_CONTRACT_TEST_BUSY=1 と
  --launcher-protocol 1 を付けて起動し、処理中にして確かめる (連携契約 v1 §9)。

.PARAMETER Strict
  「確かめていない」項目も不合格として数える (Windows の GitHub Actions で使う)。

.PARAMETER ReadyTimeoutSec
  ready を待つ秒数。

.EXAMPLE
  powershell -ExecutionPolicy Bypass -File contract\contract_check.ps1 -Exe dist\db-viewer.exe -AppId nlm.db-viewer

.NOTES
  終了コード: 0 = すべて合格 (確かめていない項目はあってよい)、1 = 不合格が1つ以上。
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][string]$Exe,
    [string[]]$ExeArgs = @(),
    [Parameter(Mandatory = $true)][string]$AppId,
    [string[]]$Modes = @('desktop', 'browser'),
    [int]$ReadyTimeoutSec = 60,
    [int]$StatusTimeoutSec = 10,
    [int]$StopTimeoutSec = 60,
    [switch]$Strict
)

Set-StrictMode -Version 2.0
$ErrorActionPreference = 'Stop'
$Utf8 = New-Object System.Text.UTF8Encoding($false)
$script:Results = New-Object System.Collections.ArrayList
$script:Started = New-Object System.Collections.ArrayList

# ------------------------------------------------------------------
# 結果
# ------------------------------------------------------------------
function Add-Result([string]$Name, [string]$Outcome, [string]$Detail) {
    [void]$script:Results.Add([pscustomobject]@{ Name = $Name; Outcome = $Outcome; Detail = $Detail })
    $mark = @{ PASS = '[合格]'; FAIL = '[不合格]'; SKIP = '[確かめていない]' }[$Outcome]
    Write-Host ("{0} {1} — {2}" -f $mark, $Name, $Detail)
}

# ------------------------------------------------------------------
# プロセス
# ------------------------------------------------------------------
function Join-Args([string[]]$Items) {
    $parts = foreach ($item in $Items) {
        if ($item -match '[\s"]' -or $item -eq '') { '"' + ($item -replace '"', '\"') + '"' } else { $item }
    }
    return ($parts -join ' ')
}

function New-StartInfo([string]$File, [string[]]$Arguments, [hashtable]$Environment = @{}) {
    $info = New-Object System.Diagnostics.ProcessStartInfo
    $info.FileName = $File
    $info.Arguments = Join-Args $Arguments
    $info.UseShellExecute = $false
    $info.CreateNoWindow = $true
    $info.RedirectStandardOutput = $true
    $info.RedirectStandardError = $true
    $info.RedirectStandardInput = $true
    $info.StandardOutputEncoding = $Utf8
    $info.StandardErrorEncoding = $Utf8
    # 試験用の処理中の印は、指定したときだけ子に渡す (前の試しから引き継がない)
    if ($info.EnvironmentVariables.ContainsKey('LAUNCHER_CONTRACT_TEST_BUSY')) { $info.EnvironmentVariables.Remove('LAUNCHER_CONTRACT_TEST_BUSY') }
    foreach ($key in $Environment.Keys) { $info.EnvironmentVariables[$key] = [string]$Environment[$key] }
    return $info
}

function Start-Tool([string[]]$ToolArgs, [hashtable]$Environment = @{}) {
    $process = New-Object System.Diagnostics.Process
    $process.StartInfo = New-StartInfo $Exe ($ExeArgs + $ToolArgs) $Environment
    [void]$process.Start()
    $process.StandardInput.Close()
    # 標準エラーは読み捨て続ける (溜まるとツールが固まる: 契約 §3)
    [void]$process.StandardError.ReadToEndAsync()
    [void]$script:Started.Add($process)
    return [pscustomobject]@{ Process = $process; Pending = $null }
}

function Read-Event($Tool, [int]$TimeoutSec) {
    # 1行読み、JSON にする。時間切れ・終了なら $null。形の問題は Problem に入れる
    $deadline = (Get-Date).AddSeconds($TimeoutSec)
    while ($true) {
        if ($null -eq $Tool.Pending) { $Tool.Pending = $Tool.Process.StandardOutput.ReadLineAsync() }
        $left = [int][Math]::Max(0, ($deadline - (Get-Date)).TotalMilliseconds)
        if (-not $Tool.Pending.Wait($left)) { return $null }
        $line = $Tool.Pending.Result
        $Tool.Pending = $null
        if ($null -eq $line) { return $null }                     # 標準出力が閉じた (終わった)
        if ($line.Trim() -eq '') { continue }
        $problem = ''
        if ($line.Length -gt 0 -and [int][char]$line[0] -eq 0xFEFF) { $problem = 'BOM が付いている'; $line = $line.Substring(1) }
        try { $event = $line | ConvertFrom-Json } catch {
            return [pscustomobject]@{ Raw = $line; Problem = "JSON ではない行: $line"; Event = $null }
        }
        return [pscustomobject]@{ Raw = $line; Problem = $problem; Event = $event }
    }
}

function Wait-ReadyEvent($Tool, [int]$TimeoutSec) {
    # progress を読み飛ばし、ready か error を返す
    $deadline = (Get-Date).AddSeconds($TimeoutSec)
    while ($true) {
        $left = [int][Math]::Max(1, ($deadline - (Get-Date)).TotalSeconds)
        $read = Read-Event $Tool $left
        if ($null -eq $read) { return $null }
        if ($null -eq $read.Event) { return $read }
        if ($read.Event.event -eq 'progress') { continue }
        return $read
    }
}

function Invoke-Once([string[]]$ToolArgs, [int]$TimeoutSec) {
    # --status / --stop を1回動かす。(終了コード, 標準出力の行, 時間切れか)
    $process = New-Object System.Diagnostics.Process
    $process.StartInfo = New-StartInfo $Exe ($ExeArgs + $ToolArgs)
    [void]$process.Start()
    $process.StandardInput.Close()
    $out = $process.StandardOutput.ReadToEndAsync()
    [void]$process.StandardError.ReadToEndAsync()
    if (-not $process.WaitForExit($TimeoutSec * 1000)) {
        try { $process.Kill() } catch {}
        return [pscustomobject]@{ Code = $null; Lines = @(); TimedOut = $true }
    }
    $process.WaitForExit()
    $lines = @($out.Result -split "`r?`n" | Where-Object { $_.Trim() -ne '' })
    return [pscustomobject]@{ Code = $process.ExitCode; Lines = $lines; TimedOut = $false }
}

function Test-Alive([int]$ProcessId) {
    try { $p = Get-Process -Id $ProcessId -ErrorAction Stop; return -not $p.HasExited } catch { return $false }
}

function Wait-Gone([int]$ProcessId, [int]$TimeoutSec) {
    $deadline = (Get-Date).AddSeconds($TimeoutSec)
    while ((Test-Alive $ProcessId) -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 200 }
    return -not (Test-Alive $ProcessId)
}

function Get-ListeningPorts([int]$ProcessId) {
    # 待ち受けているポート。調べられなければ $null (Linux の PowerShell など)
    try { Import-Module NetTCPIP -ErrorAction Stop } catch {}
    if (Get-Command Get-NetTCPConnection -ErrorAction SilentlyContinue) {
        # 「, 」で返す: 空の配列をそのまま返すと PowerShell は $null にしてしまい、
        # 「待ち受けていない」が「調べられない」に見える
        return ,@(Get-NetTCPConnection -State Listen -OwningProcess $ProcessId -ErrorAction SilentlyContinue |
                  ForEach-Object { $_.LocalPort })
    }
    # Get-NetTCPConnection が使えない Windows でも、netstat はある
    $onWindows = [System.Environment]::OSVersion.Platform -eq [System.PlatformID]::Win32NT
    if (-not $onWindows) { return $null }
    $ports = New-Object System.Collections.ArrayList
    foreach ($line in (& netstat.exe -ano -p TCP)) {
        $cols = @($line.Trim() -split '\s+')
        if ($cols.Count -ge 5 -and $cols[3] -eq 'LISTENING' -and $cols[4] -eq [string]$ProcessId) {
            [void]$ports.Add(($cols[1] -split ':')[-1])
        }
    }
    return ,@($ports)
}

function Get-Health([string]$Url) {
    # プロキシを通さずに /api/health を読む (契約 §4)
    $request = [System.Net.HttpWebRequest]::Create(($Url.TrimEnd('/') + '/api/health'))
    $request.Proxy = $null
    $request.Timeout = 5000
    $response = $request.GetResponse()
    try {
        $reader = New-Object System.IO.StreamReader($response.GetResponseStream(), $Utf8)
        return ($reader.ReadToEnd() | ConvertFrom-Json)
    } finally { $response.Close() }
}

function Has-Prop($Object, [string]$Name) { return $null -ne $Object -and $Object.PSObject.Properties.Name -contains $Name }

function Stop-Everything {
    $result = Invoke-Once @('--stop', '--force') $StopTimeoutSec
    foreach ($p in $script:Started) { try { if (-not $p.HasExited) { $p.Kill() } } catch {} }
}

# ------------------------------------------------------------------
# 確かめる
# ------------------------------------------------------------------
function Test-ReadyShape($Read, [string]$Mode, [string]$Label) {
    if ($null -eq $Read) { Add-Result "$Label ready" FAIL "$ReadyTimeoutSec 秒待っても ready も error も来ない"; return $false }
    if ($null -eq $Read.Event) { Add-Result "$Label ready" FAIL $Read.Problem; return $false }
    $e = $Read.Event
    $problems = New-Object System.Collections.ArrayList
    if ($Read.Problem) { [void]$problems.Add($Read.Problem) }
    if ($e.event -ne 'ready') {
        $message = ''; if (Has-Prop $e 'message') { $message = $e.message }
        Add-Result "$Label ready" FAIL ("ready ではなく {0} が来た: {1}" -f $e.event, $message); return $false
    }
    foreach ($key in @('protocol', 'event', 'app_id', 'mode', 'pid', 'version', 'reused')) {
        if (-not (Has-Prop $e $key)) { [void]$problems.Add("$key が無い") }
    }
    if ((Has-Prop $e 'protocol') -and -not ($e.protocol -is [int] -or $e.protocol -is [long]) ) { [void]$problems.Add('protocol が数値ではない') }
    elseif ((Has-Prop $e 'protocol') -and $e.protocol -ne 1) { [void]$problems.Add("protocol が 1 ではない ($($e.protocol))") }
    if ((Has-Prop $e 'app_id') -and $e.app_id -ne $AppId) { [void]$problems.Add("app_id が $AppId ではない ($($e.app_id))") }
    if ((Has-Prop $e 'mode') -and $e.mode -ne $Mode) { [void]$problems.Add("mode が $Mode ではない ($($e.mode))") }
    if ($Mode -eq 'browser' -and -not (Has-Prop $e 'url')) { [void]$problems.Add('ブラウザ版なのに url が無い') }
    if ($Mode -eq 'desktop' -and (Has-Prop $e 'url') -and $e.url) { [void]$problems.Add('デスクトップ版なのに url がある') }
    if ($problems.Count -gt 0) { Add-Result "$Label ready の形" FAIL ($problems -join ' / '); return $false }
    Add-Result "$Label ready の形" PASS ("pid {0}{1}" -f $e.pid, $(if ($Mode -eq 'browser') { " / $($e.url)" } else { '' }))
    return $true
}

function Test-UrlHealth($Event, [string]$Label) {
    $uri = $null
    if (-not [System.Uri]::TryCreate([string]$Event.url, 'Absolute', [ref]$uri)) { Add-Result "$Label URL と health" FAIL "URL として読めない: $($Event.url)"; return }
    $problems = @()
    if ($uri.Scheme -ne 'http') { $problems += "http ではない ($($uri.Scheme))" }
    if ($uri.Host -ne '127.0.0.1') { $problems += "ホストが 127.0.0.1 ではない ($($uri.Host))" }
    if ($problems.Count -gt 0) { Add-Result "$Label URL と health" FAIL ($problems -join ' / '); return }
    try { $health = Get-Health $Event.url } catch { Add-Result "$Label URL と health" FAIL "/api/health を読めない: $($_.Exception.Message)"; return }
    if (-not (Has-Prop $health 'app_id') -or $health.app_id -ne $AppId) { $problems += "health の app_id が合わない" }
    if (-not (Has-Prop $health 'pid') -or [int]$health.pid -ne [int]$Event.pid) { $problems += "health の pid が通知と合わない" }
    if (-not (Has-Prop $health 'ready') -or $health.ready -ne $true) { $problems += "health の ready が true ではない" }
    if ($problems.Count -gt 0) { Add-Result "$Label URL と health" FAIL ($problems -join ' / '); return }
    Add-Result "$Label URL と health" PASS "app_id・pid・ready が通知と一致"
}

function Test-Status([string]$Label, [int[]]$WantCodes, [string[]]$WantStates) {
    $r = Invoke-Once @('--status') $StatusTimeoutSec
    if ($r.TimedOut) { Add-Result "$Label --status" FAIL "$StatusTimeoutSec 秒で終わらない"; return $null }
    if ($r.Lines.Count -ne 1) { Add-Result "$Label --status" FAIL "標準出力が1行ではない ($($r.Lines.Count) 行)"; return $null }
    try { $s = $r.Lines[0] | ConvertFrom-Json } catch { Add-Result "$Label --status" FAIL "JSON ではない: $($r.Lines[0])"; return $null }
    $problems = @()
    foreach ($key in @('protocol', 'app_id', 'state', 'mode', 'pid', 'message')) { if (-not (Has-Prop $s $key)) { $problems += "$key が無い" } }
    if ((Has-Prop $s 'state') -and $WantStates -notcontains $s.state) { $problems += "state が $($s.state)" }
    if ($WantCodes -notcontains $r.Code) { $problems += "終了コードが $($r.Code)" }
    if ($problems.Count -gt 0) { Add-Result "$Label --status" FAIL ($problems -join ' / '); return $s }
    Add-Result "$Label --status" PASS ("state {0} / 終了コード {1}" -f $s.state, $r.Code)
    return $s
}

function Test-Mode([string]$Mode) {
    $label = @{ desktop = 'デスクトップ版'; browser = 'ブラウザ版' }[$Mode]
    $modeArgs = @(); if ($Mode -eq 'browser') { $modeArgs = @('--browser') }
    $managed = $modeArgs + @('--launcher-protocol', '1')

    # 1. 起動と ready
    $tool = Start-Tool $managed
    $read = Wait-ReadyEvent $tool $ReadyTimeoutSec
    if ($null -eq $read -and $tool.Process.HasExited) {
        Add-Result "$label 起動" FAIL ("ready の前に終わった (終了コード {0})" -f $tool.Process.ExitCode)
        return
    }
    if (-not (Test-ReadyShape $read $Mode $label)) { Stop-Everything; return }
    $event = $read.Event
    $toolPid = [int]$event.pid

    # 2. URL と health / デスクトップ版は待ち受けない
    if ($Mode -eq 'browser') { Test-UrlHealth $event $label }
    else {
        $ports = Get-ListeningPorts $toolPid
        if ($null -eq $ports) { Add-Result "$label 待ち受けない" SKIP 'この環境では待ち受けのポートを調べられない (Get-NetTCPConnection が無い)' }
        elseif ($ports.Count -gt 0) { Add-Result "$label 待ち受けない" FAIL ("ポート {0} で待ち受けている" -f ($ports -join ', ')) }
        else { Add-Result "$label 待ち受けない" PASS 'ポートを開いていない' }
    }

    # 3. --status
    [void](Test-Status $label @(0) @('ready', 'busy'))

    # 4. 2つ目の起動 (同じモード)
    $second = Start-Tool $managed
    $read2 = Wait-ReadyEvent $second 30
    if ($null -eq $read2 -or $null -eq $read2.Event -or $read2.Event.event -ne 'ready') {
        Add-Result "$label 2つ目の起動" FAIL '2つ目が ready を出さない'
    } else {
        $e2 = $read2.Event
        $problems = @()
        if (-not (Has-Prop $e2 'reused') -or $e2.reused -ne $true) { $problems += 'reused が true ではない' }
        if ([int]$e2.pid -ne $toolPid) { $problems += "pid が動いている方 ($toolPid) ではない ($($e2.pid))" }
        if ($Mode -eq 'browser' -and $e2.url -ne $event.url) { $problems += 'url が動いている方と違う' }
        if (-not $second.Process.WaitForExit(10000)) { $problems += '2つ目が終わらない' }
        elseif ($second.Process.ExitCode -ne 0) { $problems += "2つ目の終了コードが $($second.Process.ExitCode)" }
        if ($problems.Count -gt 0) { Add-Result "$label 2つ目の起動" FAIL ($problems -join ' / ') }
        else { Add-Result "$label 2つ目の起動" PASS '動いている方の ready (reused) を出して 0 で終わった' }
    }

    # 5. 別モードの起動
    if ($Modes.Count -ge 2) {
        $otherArgs = @('--launcher-protocol', '1'); if ($Mode -eq 'desktop') { $otherArgs = @('--browser') + $otherArgs }
        $other = Start-Tool $otherArgs
        $read3 = Wait-ReadyEvent $other 30
        $exited = $other.Process.WaitForExit(10000)
        if ($null -ne $read3 -and $null -ne $read3.Event -and $read3.Event.event -eq 'error' -and
            (Has-Prop $read3.Event 'code') -and $read3.Event.code -eq 'already_running_other_mode' -and
            $exited -and $other.Process.ExitCode -ne 0) {
            Add-Result "$label 別モードの起動" PASS 'error (already_running_other_mode) を出して 0 以外で終わった'
        } else {
            $got = '何も来ない'; if ($null -ne $read3) { $got = $read3.Raw }
            Add-Result "$label 別モードの起動" FAIL "期待と違う: $got"
        }
    } else { Add-Result "$label 別モードの起動" SKIP 'モードが1つだけのツール' }

    # 6. 標準出力を閉じてもツールが生きている (ランチャーが先に終わった場面)
    try { $tool.Process.StandardOutput.Close() } catch {}
    Start-Sleep -Seconds 2
    if (Test-Alive $toolPid) {
        $r = Invoke-Once @('--status') $StatusTimeoutSec
        if ($r.Code -eq 0) { Add-Result "$label 標準出力を閉じても動く" PASS '動き続け、--status は 0' }
        else { Add-Result "$label 標準出力を閉じても動く" FAIL "動いているが --status が $($r.Code)" }
    } else { Add-Result "$label 標準出力を閉じても動く" FAIL '標準出力を閉じたら終わった' }

    # 7. --stop と、停止後にプロセスが残らない
    $stop = Invoke-Once @('--stop') $StopTimeoutSec
    if ($stop.TimedOut) { Add-Result "$label --stop" FAIL "$StopTimeoutSec 秒で終わらない" }
    elseif ($stop.Code -ne 0) { Add-Result "$label --stop" FAIL ("終了コード {0}: {1}" -f $stop.Code, ($stop.Lines | Select-Object -First 1)) }
    elseif ($stop.Lines.Count -eq 0 -or $stop.Lines[0].TrimStart().StartsWith('{')) { Add-Result "$label --stop" FAIL '1行目が理由の文ではない' }
    else { Add-Result "$label --stop" PASS ("0 / 「{0}」" -f $stop.Lines[0]) }
    if (Wait-Gone $toolPid 15) { Add-Result "$label 停止後に残らない" PASS "pid $toolPid は終わった" }
    else { Add-Result "$label 停止後に残らない" FAIL "pid $toolPid が残っている" }
    [void](Test-Status "$label 停止後" @(1) @('stopped'))
    $again = Invoke-Once @('--stop') $StopTimeoutSec
    if ($again.Code -eq 0) { Add-Result "$label 動いていないときの --stop" PASS '0' }
    else { Add-Result "$label 動いていないときの --stop" FAIL "終了コード $($again.Code)" }
}

function Test-Busy {
    # 試験のときだけ処理中にする方法 (連携契約 v1 §9)
    $tool = Start-Tool @('--launcher-protocol', '1') @{ LAUNCHER_CONTRACT_TEST_BUSY = '1' }
    $read = Wait-ReadyEvent $tool $ReadyTimeoutSec
    if ($null -eq $read -or $null -eq $read.Event -or $read.Event.event -ne 'ready') { Add-Result '処理中の --stop が3' FAIL '処理中の起動で ready が来ない'; Stop-Everything; return }
    $toolPid = [int]$read.Event.pid
    $busy = Invoke-Once @('--status') $StatusTimeoutSec
    $state = ''
    try { $state = ($busy.Lines[0] | ConvertFrom-Json).state } catch {}
    if ($state -eq 'busy' -and $busy.Code -eq 0) { Add-Result '処理中の --status' PASS 'state busy / 終了コード 0' }
    else { Add-Result '処理中の --status' FAIL ("state {0} / 終了コード {1}" -f $state, $busy.Code) }
    $stop = Invoke-Once @('--stop') $StopTimeoutSec
    $alive = Test-Alive $toolPid
    if ($stop.Code -eq 3 -and $alive -and $stop.Lines.Count -gt 0) { Add-Result '処理中の --stop が3' PASS ("3 / 「{0}」 / 動き続けている" -f $stop.Lines[0]) }
    else { Add-Result '処理中の --stop が3' FAIL ("終了コード {0} / 動いているか {1}" -f $stop.Code, $alive) }
    $force = Invoke-Once @('--stop', '--force') $StopTimeoutSec
    if ($force.Code -eq 0 -and (Wait-Gone $toolPid 15)) { Add-Result '--force' PASS '0 で終わり、プロセスも残らない' }
    else { Add-Result '--force' FAIL ("終了コード {0} / 残っているか {1}" -f $force.Code, (Test-Alive $toolPid)) }
}

# ------------------------------------------------------------------
Write-Host "連携契約 v1 の確認: $AppId ($Exe)"
try {
    [void](Invoke-Once @('--stop', '--force') $StopTimeoutSec)       # 前の試しの残りを片付ける
    foreach ($mode in $Modes) { Test-Mode $mode }
    Test-Busy
} finally {
    Stop-Everything
}

$fail = @($script:Results | Where-Object { $_.Outcome -eq 'FAIL' }).Count
$pass = @($script:Results | Where-Object { $_.Outcome -eq 'PASS' }).Count
$skip = @($script:Results | Where-Object { $_.Outcome -eq 'SKIP' }).Count
Write-Host ("合格 {0} / 不合格 {1} / 確かめていない {2}" -f $pass, $fail, $skip)
if ($fail -gt 0) { exit 1 }
if ($Strict -and $skip -gt 0) { Write-Host '-Strict: 確かめていない項目があるので不合格にします'; exit 1 }
exit 0
