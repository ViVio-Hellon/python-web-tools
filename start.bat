@echo off
rem  --- keep this file in CP932 (Shift-JIS) with CRLF line endings ---
rem  Everything above the chcp line must stay ASCII. cmd.exe parses a .bat
rem  with the *console* code page, so the page has to be set before the
rem  first non-ASCII byte - including the bytes in these comments.
rem  In CP932 a trail byte can be 0x5C or 0x40, so U+8868 / U+30BD / U+30A1
rem  turn into a literal backslash or at-sign under a different code page.
rem  tests/test_launch_files.py enforces the encoding and this ordering.
chcp 932 >nul 2>&1
rem ===================================================================
rem  梱包資材総合ツール (ブラウザ版) 診断起動
rem
rem  普段は Start.vbs を使ってください。こちらは「起動しないとき」に
rem  原因を見るためのもので、コンソールを開いたまま経過を表示します。
rem  中身は PackagingTool.exe の呼び出しだけです(VER4.10.0)。
rem
rem      start.bat                    環境を確かめてから、ブラウザ版を開く
rem      start.bat --check            環境の確認だけして終わる
rem      start.bat --diagnostic       細かいログ(DEBUG)まで残す
rem ===================================================================
setlocal
title 梱包資材総合ツール - 診断起動
set "EXE=%~dp0梱包資材総合ツール.exe"
if not exist "%EXE%" set "EXE=%~dp0PackagingTool.exe"
if not exist "%EXE%" goto :noexe

echo === 実行環境の確認 ===
start "" /b /wait "%EXE%" --check
if errorlevel 1 goto :failed
if /i "%~1"=="--check" goto :done

echo.
echo === 起動 ===
echo 終了するときは stop.bat を実行するか、画面の「終了」を押してください。
echo.
start "" /b /wait "%EXE%" --browser --console %*
if errorlevel 1 goto :failed

echo.
echo 終了しました。この窓は閉じてかまいません。
:done
pause
endlocal
exit /b 0

:noexe
echo [エラー] 梱包資材総合ツール.exe が見つかりません: "%~dp0"
echo          アプリ一式が入ったフォルダの中から実行してください。
pause
endlocal
exit /b 1

:failed
echo.
echo [エラー] 起動できませんでした。上のメッセージを確認してください。
echo          ログ: %LOCALAPPDATA%\PackagingTool\logs の最新ファイル
pause
endlocal
exit /b 1
