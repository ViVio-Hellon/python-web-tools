<#
.SYNOPSIS
  配布用フォルダを作る(配るものだけを新しいフォルダへ写す)

.DESCRIPTION
  手でフォルダをコピーすると、端末ごとの手元のDB(まだ送っていない発注・実績)や設定まで紛れる。
  設定を一緒に配るときは、先に設定画面の「配布設定」で書き出しておく(ツールの直下の 配布設定\)。
  exe は GitHub Actions が作る PackagingTool.exe(直下に置くか -Exe で指定する)。

.EXAMPLE
  powershell -ExecutionPolicy Bypass -File scripts\make_dist.ps1
  powershell -ExecutionPolicy Bypass -File scripts\make_dist.ps1 -Out D:\配布\今回 -Zip
#>
[CmdletBinding()]
param([string]$Out = '', [string]$Exe = '', [switch]$NoSettings, [switch]$Force, [switch]$Zip)
Set-StrictMode -Version 2.0
$ErrorActionPreference = 'Stop'
$Root = Split-Path -Parent $PSScriptRoot
$ExeName = '梱包資材総合ツール.exe'
$Inner = '資材ツール'
$Include = 'README.md', 'Start.vbs', 'start.bat', 'stop.bat', 'launcher_check.bat', 'launcher_stop.bat', 'app', 'config', 'docs', 'scripts'
$Labels = @{
    master_db_dir = '梱包資材マスタの置き場所'; lot_db_dir = '仕掛台帳の置き場所'; lot_db_dir2 = '仕掛台帳の2つ目の置き場所'
    lot_db2_files = '仕掛台帳の2つ目のファイル名'; ls4_db_dir = 'LS4LOT の置き場所'; ls4_db_name = 'LS4LOT のファイル名'
    nippou_db_dir = '日報データの置き場所'; kanban_db_dir = '看板マスタの置き場所'; threshold_db_dir = 'パレット閾値マスタの置き場所'
    spec_sheet_url = '包装仕様書の図面URL'; auto_import_on_start = '起動時の自動取り込み'; export_dir = '書き出し先'
    order_csv_dir = '発注CSVの出力先'; log_dir = 'ログの出力先'; admin_password = '管理者パスワード'; position = '拠点(ラインごとに違う)'
}
function Stop-With([string]$Text) { [Console]::Error.WriteLine($Text); exit 1 }

$version = (Get-Content -LiteralPath "$Root\config\app.json" -Raw -Encoding UTF8 | ConvertFrom-Json).version
if (-not $Out) { $Out = Join-Path (Split-Path -Parent $Root) "資材複合ツール_VER$version" }
$parent = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Out)
$dest = Join-Path $parent $Inner
if (("$dest\").StartsWith("$Root\", [StringComparison]::OrdinalIgnoreCase)) {
    Stop-With "ツールのフォルダの中には作れません: $dest`n(次に作るとき、前に作ったものまで写してしまいます)"
}
if (-not $Exe) { $Exe = "$Root\PackagingTool.exe", "$Root\src-tauri\target\release\PackagingTool.exe" | Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1 }
if (-not $Exe -or -not (Test-Path -LiteralPath $Exe -PathType Leaf)) {
    Stop-With 'exe がありません。GitHub Actions で作った PackagingTool.exe を、ツールのフォルダの直下に置くか -Exe で指定してから作り直してください。'
}
$missing = @($Include | Where-Object { -not (Test-Path -LiteralPath "$Root\$_") })
if ($missing) { Stop-With ('配るはずのファイルがありません: ' + ($missing -join ', ')) }
if ((Test-Path -LiteralPath $dest) -and @(Get-ChildItem -LiteralPath $dest -Force)) {
    if (-not $Force) { Stop-With "$dest はもうあって、中身があります。`n別の場所を -Out で指定するか、-Force で作り直してください。" }
    Remove-Item -LiteralPath $dest -Recurse -Force
}
New-Item -ItemType Directory -Force -Path $dest | Out-Null
foreach ($name in $Include) { Copy-Item -LiteralPath "$Root\$name" -Destination $dest -Recurse }
Copy-Item -LiteralPath $Exe -Destination (Join-Path $dest $ExeName)
$lines = @("配布用フォルダを作りました: $dest", "版: VER$version", "exe を入れました: $ExeName(元: $Exe)")

$settings = "$Root\配布設定"
if (-not $NoSettings -and (Test-Path -LiteralPath $settings -PathType Container)) {
    Copy-Item -LiteralPath $settings -Destination $dest -Recurse
    $lines += '配布設定 フォルダを入れました(配った先が起動時に読み込みます):'
    foreach ($file in Get-ChildItem -LiteralPath $settings -Filter *.json) {
        $data = Get-Content -LiteralPath $file.FullName -Raw -Encoding UTF8 | ConvertFrom-Json
        if ($data.PSObject.Properties.Name -notcontains 'settings' -or -not $data.settings) { continue }
        foreach ($p in $data.settings.PSObject.Properties) {
            $label = if ($Labels.ContainsKey($p.Name)) { $Labels[$p.Name] } else { $p.Name }
            # パスワードの値は出さない
            $shown = if ($p.Name -eq 'admin_password') { '(設定済み)' } elseif ($p.Value -is [bool]) { if ($p.Value) { 'する' } else { 'しない' } } elseif ($p.Value -is [string]) { $p.Value } else { $p.Value | ConvertTo-Json -Compress }
            $lines += "  ${label}: $shown"
        }
    }
    if (Test-Path -LiteralPath "$settings\配置図") { Get-ChildItem -LiteralPath "$settings\配置図" -Filter *.json | ForEach-Object { $lines += "  配置図: $($_.Name)" } }
}
else {
    $lines += '配布設定は入れていません。配った先で1台ずつ設定画面から取り込み元を設定してください。'
}
# 入っていてはいけないもの(端末ごとの中身・開発のもの・Python)
$leaked = @(Get-ChildItem -LiteralPath $dest -Recurse -Force | Where-Object { $_.Name -match '\.(py|pyc|db|db-wal|db-shm|tmp)$' -or $_.Name -in 'user_config.json', '__pycache__', '.git', 'src-tauri', 'tests' })
if ($leaked) {
    Remove-Item -LiteralPath $dest -Recurse -Force
    Stop-With ('配ってはいけないものが入ったため、作るのをやめました: ' + ($leaked.Name -join ', '))
}
$lines += '配った先で scripts\make_shortcuts.vbs をダブルクリックすると、ツールのフォルダに Start.vbs と exe のショートカットができます。'
$lines += "ファイル数: $(@(Get-ChildItem -LiteralPath $dest -Recurse -File).Count)"
$memo = @("梱包資材総合ツール 配布メモ($(Get-Date -Format 'yyyy-MM-dd HH:mm'))", '') + $lines + @(
    '', '配った先ですること(Python は要りません)',
    '  1. このフォルダを好きな場所に置く(以前の版のフォルダに上書きしない)',
    "  2. $ExeName で起動する(デスクトップ版。ポートを使いません)。",
    '     ブラウザで使うときは Start.vbs(中身は exe --browser)。',
    '     配布設定があれば、このとき読み込みます',
    '  3. 設定画面の「動作」で拠点を選ぶ(拠点はラインごとに違います)',
    '', '以前の版から入れ替えるとき(上の1〜3の代わり)',
    '  1. 古い版のツールを閉じる(終了ボタン)',
    '  2. 古いフォルダに data フォルダがあれば、フォルダごと新しいフォルダへ写す',
    "  3. 新しいフォルダの $ExeName(または Start.vbs)で起動する。拠点も設定も前のまま使えます",
    '  4. 別の端末の data は写さない(その端末の未送信分を持ち込みます)',
    '', '入れていないもの: data(端末ごとの中身)・logs・export', '')
[IO.File]::WriteAllText((Join-Path $dest '配布メモ.txt'), ($memo -join "`r`n"), (New-Object Text.UTF8Encoding $true))

if ($Zip) {
    Add-Type -AssemblyName System.IO.Compression, System.IO.Compression.FileSystem
    $archive = "$parent.zip"
    if (Test-Path -LiteralPath $archive) { Remove-Item -LiteralPath $archive -Force }
    $z = [IO.Compression.ZipFile]::Open($archive, 'Create')
    try {
        foreach ($f in Get-ChildItem -LiteralPath $dest -Recurse -File) {
            $inside = $f.FullName.Substring($parent.Length + 1).Replace('\', '/')
            [void][IO.Compression.ZipFileExtensions]::CreateEntryFromFile($z, $f.FullName, $inside)
        }
    }
    finally { $z.Dispose() }
    $lines += "zip も作りました: $archive"
}
$lines
exit 0
