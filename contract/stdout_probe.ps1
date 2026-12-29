# Contract v1 section 2/8: the GUI-subsystem exe must write to a redirected stdout
# (launcher pipes and launcher_check.bat / launcher_stop.bat). ASCII only (Windows PowerShell 5.1).
param([Parameter(Mandatory = $true)][string]$Dir)
$ErrorActionPreference = 'Stop'
$fail = 0
function Run([string]$File, [string]$Arguments, [int]$WantCode, [string]$Label) {
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $File
    $psi.Arguments = $Arguments
    $psi.UseShellExecute = $false
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.StandardOutputEncoding = New-Object System.Text.UTF8Encoding($false)
    $psi.CreateNoWindow = $true
    $p = [System.Diagnostics.Process]::Start($psi)
    $out = $p.StandardOutput.ReadToEnd()
    $null = $p.StandardError.ReadToEnd()
    $p.WaitForExit()
    $lines = @($out -split "`r?`n" | Where-Object { $_ -ne '' })
    $ok = ($p.ExitCode -eq $WantCode) -and ($lines.Count -ge 1)
    Write-Host ("{0}: exit {1} (want {2}) lines {3}: {4}" -f $Label, $p.ExitCode, $WantCode, $lines.Count, ($lines -join ' | '))
    if (-not $ok) { $script:fail++ }
    return $lines
}
$exe = Join-Path $Dir 'PackagingTool.exe'
$json = @(Run $exe '--status' 1 'exe --status')
if ($json.Count -eq 1) { $s = $json[0] | ConvertFrom-Json; if ($s.state -ne 'stopped') { $fail++ } }
[void](Run $exe '--status --text' 1 'exe --status --text')
[void](Run $exe '--stop' 0 'exe --stop (not running)')
[void](Run 'cmd.exe' ('/c "' + (Join-Path $Dir 'launcher_check.bat') + '"') 1 'launcher_check.bat')
[void](Run 'cmd.exe' ('/c "' + (Join-Path $Dir 'launcher_stop.bat') + '"') 0 'launcher_stop.bat')
if ($fail -gt 0) { Write-Host "FAILED: $fail"; exit 1 }
Write-Host 'stdout probe: all passed'
exit 0
