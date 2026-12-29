@echo off
rem  --- keep this file in CP932 (Shift-JIS) with CRLF line endings ---
rem  Keep everything above the chcp line ASCII; see start.bat for why.
chcp 932 >nul 2>&1
rem ===================================================================
rem  梱包資材総合ツール 停止(窓・ブラウザ版のどちらも。VER4.10.0)
rem
rem  このアプリだけを止めます。中身は PackagingTool.exe --stop の呼び出しだけです。
rem  4.9.10 以前の版が動いていれば、その版の止め方(process_manager.py)で止めます。
rem
rem  戻り値:
rem      0 = 止めた・もともと動いていない
rem      3 = 処理中・保存していない変更・管理者以外停止モード中なので止めない
rem      1 = そのほかで止められない
rem  3 のときは理由を見せて「強制終了しますか (Y/N)」と聞きます。Y のときだけ止めます。
rem  何も選ばずに Enter なら止めません。キーを押せない状態で呼ばれたら聞かずに 3 を返します。
rem
rem  /nopause を付けるか、環境変数 STOP_NOPAUSE=1 なら、質問も最後の一時停止もしません
rem  (業務ツール統合ランチャー 1.8.9 は STOP_NOPAUSE=1 を付けて呼ぶ)。
rem  ランチャー(連携契約 v1)は launcher_stop.bat を使います(質問を出しません)。
rem ===================================================================
setlocal
set "NOPAUSE=0"
if "%STOP_NOPAUSE%"=="1" set "NOPAUSE=1"
for %%A in (%*) do if /i "%%~A"=="/nopause" set "NOPAUSE=1"
title 梱包資材総合ツール - 停止
set "EXE=%~dp0梱包資材総合ツール.exe"
if not exist "%EXE%" set "EXE=%~dp0PackagingTool.exe"
if not exist "%EXE%" goto :noexe

start "" /b /wait "%EXE%" --stop %*
set "CODE=%errorlevel%"
if "%CODE%"=="0" goto :end
if not "%CODE%"=="3" goto :failed
if "%NOPAUSE%"=="1" goto :end
start "" /b /wait "%EXE%" --can-ask
if errorlevel 1 goto :end

echo.
set "ANSWER="
set /p "ANSWER=強制終了しますか (Y/N)? 保存していない変更は消えます。Enter だけなら N: "
if /i not "%ANSWER%"=="Y" goto :end
start "" /b /wait "%EXE%" --stop --force
set "CODE=%errorlevel%"
if "%CODE%"=="0" goto :end

:failed
if not "%NOPAUSE%"=="1" pause
:end
endlocal & exit /b %CODE%

:noexe
echo 梱包資材総合ツール.exe が見つかりません: "%~dp0"
if not "%NOPAUSE%"=="1" pause
endlocal & exit /b 1
