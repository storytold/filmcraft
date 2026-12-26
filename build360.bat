@echo off
rem Build FilmCraft with the Insta360 SDKs configured, then run whatever cargo
rem command follows:  build360.bat test -p filmcraft-mediasdk -p filmcraft-metadatasdk
rem
rem The MSVC environment comes from the self-contained setup script the
rem SecretVideoEditor workspace generated (VC + Windows SDK, no VS install
rem needed). The SDK packages are the extracted Insta360 downloads:
rem   INSTA360_MEDIASDK_DIR    - the MediaSDK 3.2.0 package (include + lib + bin)
rem   INSTA360_METADATASDK_DIR - the MetaDataSDK 2.0.2 package
rem Both crates compile their C++ shims only when these point at real packages;
rem without them they build their stubs (see docs/architecture.md, L0).
call "C:\Users\iiitp\Documents\Projects\SecretVideoEditor\filmcraft-fork\target\msvc\setup_x64.bat" >nul
if errorlevel 1 (
    echo build360: MSVC setup failed
    exit /b 1
)
cd /d "%~dp0"
set "INSTA360_MEDIASDK_DIR=C:\Users\iiitp\Documents\Projects\insta360\MediaSDK-3.2.0-win64"
set "INSTA360_METADATASDK_DIR=C:\Users\iiitp\AppData\Local\Programs\ArtCraft Launcher Fork\Windows_CameraSDK-2.2.4_MediaSDK-3.2.0\_extracted\metadatasdk\InsMetaDataSDK-20260629_184853-2.0.2-win64-default"
rem The test binaries and the app link MediaSDK.dll / InsMetaDataSDK.dll: put
rem the packages' bin directories on PATH so `cargo test` finds them, and
rem hard-link the DLLs beside target\debug so the exe finds them too.
set "PATH=%INSTA360_MEDIASDK_DIR%\bin;%INSTA360_METADATASDK_DIR%\bin;%PATH%"

cargo %*
set "RC=%ERRORLEVEL%"

rem Hard-link (no extra disk) every SDK DLL beside the debug binaries, falling
rem back to a copy across volumes.
for %%f in ("%INSTA360_MEDIASDK_DIR%\bin\*.dll" "%INSTA360_METADATASDK_DIR%\bin\*.dll") do (
    if exist "target\debug\%%~nxf" del "target\debug\%%~nxf"
    mklink /H "target\debug\%%~nxf" "%%f" >nul 2>&1 || copy /Y "%%f" "target\debug\" >nul
)
rem The packages ship 14.29-era CRT copies (msvcp140*, vcruntime140*, ucrtbase,
rem concrt140) plus api-set stubs. FilmCraft builds against the system's newer
rem CRT, and this directory shadows System32 in the DLL search order — the
rem stale copies would load instead and break the STL ABI inside the SDK DLLs
rem (null-mutex crash mid-stitch in the fork, dump 2026-12-25). The system
rem runtime is forward-compatible, so delete the shadowing copies.
for %%f in (msvcp140.dll msvcp140_1.dll msvcp140_2.dll msvcp140_atomic_wait.dll msvcp140_codecvt_ids.dll vcruntime140.dll vcruntime140_1.dll ucrtbase.dll concrt140.dll) do if exist "target\debug\%%f" del "target\debug\%%f"
if exist "target\debug\api-ms-win-*.dll" del "target\debug\api-ms-win-*.dll"

rem NOTE (phase 6): the bake helper must be a RELEASE build — a debug-CRT shim
rem misbehaves inside the release MediaSDK.dll. When the helper binary exists,
rem build it with --release and copy target\release\<helper>.exe to target\debug.

exit /b %RC%