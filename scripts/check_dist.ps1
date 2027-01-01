<#
.SYNOPSIS
  配る zip(か、それを展開したフォルダ)の中身がそろっているか(欠けも余りも)を確かめる
.DESCRIPTION
  比べる相手はこのリポジトリ。1つでも欠ける・大きさが違う・Python のファイルや端末ごとの中身が入っていれば 1 で終わる。
#>
param([string]$Zip = '', [string]$Folder = '', [Parameter(Mandatory = $true)][string]$Exe)
Set-StrictMode -Version 2.0
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.IO.Compression, System.IO.Compression.FileSystem
$Root = Split-Path -Parent $PSScriptRoot
$want = @{}
foreach ($name in 'README.md', 'Start.vbs', 'start.bat', 'stop.bat', 'launcher_check.bat', 'launcher_stop.bat') { $want["資材ツール/$name"] = (Get-Item -LiteralPath "$Root\$name").Length }
foreach ($dir in 'app', 'config', 'docs', 'scripts') {
    foreach ($f in Get-ChildItem -LiteralPath "$Root\$dir" -Recurse -File) { $want['資材ツール/' + $f.FullName.Substring($Root.Length + 1).Replace('\', '/')] = $f.Length }
}
$want['資材ツール/梱包資材総合ツール.exe'] = (Get-Item -LiteralPath $Exe).Length
# 名前で決め打ちにするもの(リポジトリからも消えていたら気づけるように)
$must = 'app/templates/selection.html', 'app/static/js/nav.js', 'config/app.json', 'config/places.json', 'scripts/make_shortcuts.vbs', '配布メモ.txt'
$bad = @()
$have = @{}
if ($Folder) {
    $top = (Resolve-Path -LiteralPath $Folder).ProviderPath.TrimEnd('\', '/')
    foreach ($f in Get-ChildItem -LiteralPath $top -Recurse -File) { $have[$f.FullName.Substring($top.Length + 1).Replace('\', '/')] = $f.Length }
}
else {
    $z = [IO.Compression.ZipFile]::OpenRead((Resolve-Path -LiteralPath $Zip).ProviderPath)
    try { foreach ($e in $z.Entries) { $have[$e.FullName] = $e.Length } } finally { $z.Dispose() }
}
foreach ($k in $want.Keys) {
    if (-not $have.ContainsKey($k)) { $bad += "欠けている: $k" } elseif ($have[$k] -ne $want[$k]) { $bad += "大きさが違う: $k" }
}
foreach ($m in $must) { if (-not $have.ContainsKey("資材ツール/$m")) { $bad += "欠けている: $m" } }
foreach ($k in $have.Keys) {
    if (-not $want.ContainsKey($k) -and $k -ne '資材ツール/配布メモ.txt') { $bad += "余分: $k" }
    if ($k -match '\.pyc?$|python[\d.]*\.(exe|dll)$|user_config|\.db$') { $bad += "入ってはいけない: $k" }
}
$bad
if ($bad) { "結果: NG($($bad.Count))"; exit 1 }
"結果: OK($($have.Count) ファイル)"
exit 0
