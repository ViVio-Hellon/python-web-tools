# 版を上げる(開発用)。 powershell -ExecutionPolicy Bypass -File tools\bump.ps1 4.11.1 "見出し" 本文.txt
param([Parameter(Mandatory = $true)][string]$Version, [Parameter(Mandatory = $true)][string]$Title, [Parameter(Mandatory = $true)][string]$BodyFile)
$ErrorActionPreference = 'Stop'
$Root = Split-Path -Parent $PSScriptRoot
$Utf8 = New-Object Text.UTF8Encoding $false
function Edit([string]$Name, [string]$Pattern, [string]$New) {
    $path = Join-Path $Root $Name
    $text = [IO.File]::ReadAllText($path)
    $re = [regex]$Pattern
    if (-not $re.IsMatch($text)) { throw "${Name}: 版の書いてある所が見つかりません" }
    [IO.File]::WriteAllText($path, $re.Replace($text, [Text.RegularExpressions.MatchEvaluator] { param($m) $New.Replace('<1>', $m.Groups[1].Value) }, 1), $Utf8)
}
$body = [IO.File]::ReadAllText((Resolve-Path -LiteralPath $BodyFile).ProviderPath).Trim().Replace("`r`n", "`n")
Edit 'config\app.json' '"version": "[\d.]+"' "`"version`": `"$Version`""
Edit 'src-tauri\tauri.conf.json' '"version": "[\d.]+"' "`"version`": `"$Version`""
Edit 'README.md' 'VER[\d.]+' "VER$Version"
Edit 'src-tauri\Cargo.toml' '(?m)^version = "[\d.]+"' "version = `"$Version`""
Edit 'src-tauri\Cargo.lock' '(name = "packaging-tool-desktop"\r?\nversion = )"[\d.]+"' "<1>`"$Version`""
Edit 'docs\変更履歴.md' '(<!-- 目次ここまで -->)\r?\n\r?\n' "<1>`n`n## VER$Version`n`n### $Title`n`n$body`n`n"
$Version
