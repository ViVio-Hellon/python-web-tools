# 「試しに起動.bat」の中身。**設定とデータの写しだけ**を使って、梱包資材総合ツールを起動する
#
# - この PC の設定・手元のデータ(%LOCALAPPDATA%\PackagingTool)と、設定に入っている共有の台帳・マスタを
#   「試し用データ」フォルダへ写す。元のファイルは読むだけで、何も書かない
# - 写した設定の置き場所(共有フォルダ・書き出し先・ログの出力先など)は、全部「試し用データ」の中の写しへ
#   書き換える。試しの操作(発注・受払・作業済みの印など)は共有へ届かない
# - 配布設定(ツールの直下の 配布設定\)は読ませない(共有の置き場所が入っているため)
# - 2回目からは前の写しをそのまま使う。写し直すときは「試し用データ」フォルダを消してから起動する
# - 共有に届かず、手元のデータも無い PC では、空のまま起動する(画面が「未取り込み」を知らせる)
Set-StrictMode -Version 2.0
$ErrorActionPreference = 'Stop'
$Top = Split-Path -Parent $PSScriptRoot
$Tool = Join-Path $Top '資材ツール'
$Trial = Join-Path $Top '試し用データ'
$Done = Join-Path $Trial '写しました.txt'
$Local = Join-Path $Trial '手元の写し\PackagingTool'
$Exe = Join-Path $Tool '梱包資材総合ツール.exe'
$Utf8 = New-Object Text.UTF8Encoding $false
# 写さないもの(その端末の記録・動いている印・作業の写し)
$SkipDirs = 'logs', 'runtime', 'pycache', '__pycache__', 'work', 'cache', 'EBWebView'
$Keys = 'master_db_dir', 'accdb_dir', 'lot_db_dir', 'lot_db_dir2', 'ls4_db_dir', 'nippou_db_dir', 'kanban_db_dir', 'threshold_db_dir'

function Shared([string]$Key) { Join-Path $Trial "共有の写し\$Key" }

function Copy-DataFiles([string]$From, [string]$To) {
    New-Item -ItemType Directory -Force -Path $To | Out-Null
    try { $files = @(Get-ChildItem -LiteralPath $From -File -ErrorAction Stop | Where-Object { $_.Extension -in '.sqlite3', '.db', '.accdb', '.mdb', '.json', '.csv' -and $_.Length -le 300MB }) }
    catch { Write-Host "  届きません($From): $($_.Exception.Message)"; return }
    $n = 0
    foreach ($f in $files) {
        try { Copy-Item -LiteralPath $f.FullName -Destination $To; $n++ } catch { Write-Host "  写せませんでした($($f.Name)): $($_.Exception.Message)" }
    }
    Write-Host "  写しました: $From(${n}件)"
}

function Copy-Local([string]$From, [string]$To) {
    New-Item -ItemType Directory -Force -Path $To | Out-Null
    foreach ($i in Get-ChildItem -LiteralPath $From -Force) {
        if ($i.PSIsContainer) { if ($i.Name -notin $SkipDirs) { Copy-Local $i.FullName (Join-Path $To $i.Name) } }
        elseif ($i.Extension -notin '.lock', '.log') { Copy-Item -LiteralPath $i.FullName -Destination $To }
    }
}

function Initialize-Copies {
    if (Test-Path -LiteralPath $Done) { Write-Host "前に写したものを使います: $Trial"; return }
    # 途中でやめた写し(この道具が作るフォルダだけ)
    if (Test-Path -LiteralPath $Trial) { Remove-Item -LiteralPath $Trial -Recurse -Force }
    Write-Host 'この PC の設定と手元のデータを写しています…'
    $src = Join-Path $env:LOCALAPPDATA 'PackagingTool'
    if (Test-Path -LiteralPath $src) { Copy-Local $src $Local; Write-Host "  写しました: $src" }
    else { New-Item -ItemType Directory -Force -Path $Local | Out-Null; Write-Host '  この PC にはまだ手元のデータがありません' }
    $path = Join-Path $Local 'data\user_config.json'
    $settings = New-Object PSObject
    if (Test-Path -LiteralPath $path) {
        try { $read = Get-Content -LiteralPath $path -Raw -Encoding UTF8 | ConvertFrom-Json; if ($read -is [Management.Automation.PSCustomObject]) { $settings = $read } } catch { }
    }
    Write-Host '共有の台帳とマスタを写しています(届かないときは少し時間がかかります)…'
    $places = Get-Content -LiteralPath (Join-Path $Tool 'config\places.json') -Raw -Encoding UTF8 | ConvertFrom-Json
    $defaults = @{ master_db_dir = $places.master; lot_db_dir = $places.lot }
    foreach ($key in $Keys) {
        $value = $defaults[$key]
        if ($settings.PSObject.Properties.Name -contains $key) {
            if ($settings.$key -is [string] -and $settings.$key.Trim()) { $value = $settings.$key.Trim() }
            $settings.PSObject.Properties.Remove($key)
        }
        if (-not $value) { continue }
        Copy-DataFiles $value (Shared $key)
        $settings | Add-Member -NotePropertyName $key -NotePropertyValue (Shared $key)
    }
    # 書き出し先・発注CSV・ログの出力先は写しの中へ(写しの外へ書かない)
    foreach ($pair in ('export_dir', '書き出し'), ('order_csv_dir', '書き出し'), ('log_dir', 'ログ')) {
        $to = Join-Path $Trial $pair[1]
        New-Item -ItemType Directory -Force -Path $to | Out-Null
        $settings | Add-Member -NotePropertyName $pair[0] -NotePropertyValue $to -Force
    }
    New-Item -ItemType Directory -Force -Path (Split-Path -Parent $path) | Out-Null
    [IO.File]::WriteAllText($path, ($settings | ConvertTo-Json -Depth 50), $Utf8)
    [IO.File]::WriteAllText($Done, "このフォルダは「試しに起動.bat」が作った写しです。消すと、次の起動で写し直します。`r`n", (New-Object Text.UTF8Encoding $true))
}

if (-not (Test-Path -LiteralPath $Exe)) { Write-Host "[エラー] $Exe が見つかりません。zip を全部展開してから起動してください。"; exit 1 }
Get-ChildItem Env: | Where-Object { $_.Name -like 'PACKAGING_TOOL_*' -and $_.Name -ne 'PACKAGING_TOOL_QUIET' } | ForEach-Object { Remove-Item "Env:$($_.Name)" }
$env:PACKAGING_TOOL_ROOT = $Tool
$env:PACKAGING_TOOL_LOCAL_DIR = $Local
# 配布設定(共有の置き場所が入っている)を読ませない
$env:PACKAGING_TOOL_DISTRIBUTION_DIR = Join-Path $Trial '配布設定'
# 設定が消えても既定の共有へ行かないように、既定も写しへ向ける
$env:PACKAGING_TOOL_MASTER_DB_DIR = Shared 'master_db_dir'
$env:PACKAGING_TOOL_LOT_DB_DIR = Shared 'lot_db_dir'
$env:PACKAGING_TOOL_KANBAN_DB_DIR = Shared 'master_db_dir'
$env:PACKAGING_TOOL_THRESHOLD_DB_DIR = Shared 'master_db_dir'
$env:PACKAGING_TOOL_EXPORT_DIR = Join-Path $Trial '書き出し'
$env:WEBVIEW2_USER_DATA_FOLDER = Join-Path $Trial '窓'
if ($args -contains '--status' -or $args -contains '--stop') {
    # 自動の確認用(写しは作らない)
    $p = Start-Process -FilePath $Exe -ArgumentList $args -WorkingDirectory $Top -PassThru -Wait -WindowStyle Hidden
    exit $p.ExitCode
}
Initialize-Copies
New-Item -ItemType Directory -Force -Path $env:PACKAGING_TOOL_DISTRIBUTION_DIR | Out-Null
if ($args) { Start-Process -FilePath $Exe -ArgumentList $args -WorkingDirectory $Trial } else { Start-Process -FilePath $Exe -WorkingDirectory $Trial }
Write-Host '起動しました。この窓は閉じます。'
exit 0
