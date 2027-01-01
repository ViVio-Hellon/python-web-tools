# この Windows(Actions の使い捨ての箱)から Python を消し、どこからも呼べないことを確かめる。**現場の PC では使わない**
param([switch]$CheckOnly)
$ErrorActionPreference = 'Stop'
if (-not $env:GITHUB_ACTIONS) { 'Actions の箱の中だけで使います'; exit 1 }
$names = 'python*.exe', 'pythonw*.exe', 'py.exe', 'pyw.exe', 'pip*.exe'
$roots = @('C:\hostedtoolcache\windows\Python', 'C:\hostedtoolcache\windows\PyPy', 'C:\Miniconda', 'C:\Program Files\Python*', 'C:\Python*', "$env:LOCALAPPDATA\Programs\Python")
if (-not $CheckOnly) {
    foreach ($root in $roots) { Get-Item $root -Force -ErrorAction SilentlyContinue | ForEach-Object { "消す: $($_.FullName)"; cmd /c rd /s /q "$($_.FullName)" } }
    foreach ($dir in ($env:PATH -split ';') + "$env:LOCALAPPDATA\Microsoft\WindowsApps" + 'C:\Windows' | Where-Object { $_ } | Select-Object -Unique) {
        foreach ($n in $names) { Get-ChildItem -Path (Join-Path $dir $n) -Force -ErrorAction SilentlyContinue | ForEach-Object { "消す: $($_.FullName)"; cmd /c del /f /q "$($_.FullName)" } }
    }
    foreach ($key in 'HKLM:\SOFTWARE\Python', 'HKLM:\SOFTWARE\WOW6432Node\Python', 'HKCU:\SOFTWARE\Python') { if (Test-Path $key) { Remove-Item $key -Recurse -Force } }
}
$left = @('python', 'python3', 'pythonw', 'py', 'pyw', 'pip' | ForEach-Object { Get-Command $_ -CommandType Application -ErrorAction SilentlyContinue } | ForEach-Object { $_.Source })
$left += @($roots | ForEach-Object { Get-Item $_ -Force -ErrorAction SilentlyContinue } | ForEach-Object { Get-ChildItem $_.FullName -Recurse -Filter python*.exe -ErrorAction SilentlyContinue } | ForEach-Object { $_.FullName })
if ($left) { '[NG] Python が残っています: ' + ($left -join ', '); exit 1 }
'[OK] この Windows に Python はありません'
exit 0
