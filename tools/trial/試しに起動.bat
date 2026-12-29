@echo off
rem  --- keep this file in CP932 (Shift-JIS) with CRLF line endings ---
rem  Keep everything above the chcp line ASCII; see start.bat for why.
chcp 932 >nul 2>&1
rem ===================================================================
rem  梱包資材総合ツール を試しに起動する(VER4.10.0)
rem
rem  zip を全部展開してから、このファイルをダブルクリックします。
rem  設定とデータは「試し用データ」フォルダに写したものだけを使います。
rem  共有フォルダと、ふだん使っているツールのデータには書き込みません。
rem ===================================================================
setlocal
title 梱包資材総合ツール - 試しに起動
set "PYTHONIOENCODING="
python -c "" >nul 2>&1
if errorlevel 1 goto :py
python "%~dp0中身\trial.py" %*
goto :end
:py
py -3 -c "" >nul 2>&1
if errorlevel 1 goto :nopython
py -3 "%~dp0中身\trial.py" %*
:end
set "CODE=%errorlevel%"
if not "%CODE%"=="0" if "%~1"=="" pause
endlocal & exit /b %CODE%
:nopython
echo [エラー] Python が見つかりません。
if "%~1"=="" pause
endlocal & exit /b 1
