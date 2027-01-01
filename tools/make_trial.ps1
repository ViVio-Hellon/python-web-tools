<#
.SYNOPSIS
  「試しに起動.bat」入りの一式を作る(GitHub Actions の成果物 PackagingTool-NoPython-trial)
.DESCRIPTION
  <Out>\試しに起動.bat・<Out>\資材ツール\(配る形の一式)・<Out>\中身\trial.ps1。設定とデータは写しで動く(共有・実データに書かない)。
#>
param([Parameter(Mandatory = $true)][string]$Exe, [Parameter(Mandatory = $true)][string]$Out)
$ErrorActionPreference = 'Stop'
$Root = Split-Path -Parent $PSScriptRoot
powershell -NoProfile -ExecutionPolicy Bypass -File "$Root\scripts\make_dist.ps1" -Exe $Exe -Out $Out -NoSettings
if ($LASTEXITCODE) { exit 1 }
New-Item -ItemType Directory -Force -Path "$Out\中身" | Out-Null
Copy-Item -LiteralPath "$Root\tools\trial\試しに起動.bat" -Destination $Out
Copy-Item -LiteralPath "$Root\tools\trial\trial.ps1" -Destination "$Out\中身"
exit 0
