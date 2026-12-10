@echo off
setlocal EnableDelayedExpansion
cd /d "%~dp0"

echo ============================================================
echo   o2mania-rs  --  Windows release builder
echo ============================================================
echo.

set "CARGO_HOME=%USERPROFILE%\.cargo"
set "PATH=%CARGO_HOME%\bin;%PATH%"
set "TARGET=x86_64-pc-windows-msvc"
if /i "%~1"=="gnu" set "TARGET=x86_64-pc-windows-gnu"

where cargo >nul 2>nul
if errorlevel 1 (
    echo [i] Rust not found. Downloading rustup-init.exe ...
    powershell -NoProfile -ExecutionPolicy Bypass -Command "Invoke-WebRequest -Uri 'https://win.rustup.rs/x86_64' -OutFile '%TEMP%\rustup-init.exe' -UseBasicParsing"
    if errorlevel 1 goto :fail
    "%TEMP%\rustup-init.exe" -y --default-toolchain stable --default-host x86_64-pc-windows-msvc
    if errorlevel 1 goto :fail
)

where cargo >nul 2>nul
if errorlevel 1 (
    echo [!] cargo is still not on PATH. Open a NEW terminal and run this script again.
    goto :fail
)

if /i "%TARGET%"=="x86_64-pc-windows-msvc" (
    where cl >nul 2>nul
    if errorlevel 1 (
        echo [!] MSVC linker not detected.
        echo     Install "Desktop development with C++" via Visual Studio Build Tools,
        echo     or run:  build_windows.bat gnu   ^(requires mingw-w64^)
        echo     Continuing anyway - cargo will print the exact error if it fails.
    )
) else (
    echo [i] GNU target: static CRT enabled via RUSTFLAGS.
    set "RUSTFLAGS=-C target-feature=+crt-static"
)

echo [1/4] rustup target add %TARGET%
rustup target add %TARGET%
if errorlevel 1 goto :fail

echo [2/4] building o2mania-rs.exe
cargo build --release --target %TARGET% --bin o2mania-rs
if errorlevel 1 goto :fail

echo [3/4] building ojninfo.exe ^(headless^)
cargo build --release --target %TARGET% --no-default-features --bin ojninfo
if errorlevel 1 goto :fail

echo [4/4] packaging portable zip
set "DIST=dist\o2mania-rs-windows-x86_64"
if exist "%DIST%" rmdir /s /q "%DIST%"
mkdir "%DIST%"
copy /y "target\%TARGET%\release\o2mania-rs.exe" "%DIST%\" >nul
if errorlevel 1 goto :fail
copy /y "target\%TARGET%\release\ojninfo.exe" "%DIST%\" >nul
if errorlevel 1 goto :fail
xcopy /e /i /q assets "%DIST%\assets" >nul
if errorlevel 1 goto :fail

>  "%DIST%\README.txt" echo o2mania-rs  --  Windows portable build
>> "%DIST%\README.txt" echo.
>> "%DIST%\README.txt" echo Double-click o2mania-rs.exe to play the bundled demo song.
>> "%DIST%\README.txt" echo Keep the assets folder next to the exe, or pass --songs ^<DIR^>.
>> "%DIST%\README.txt" echo.
>> "%DIST%\README.txt" echo Examples:
>> "%DIST%\README.txt" echo   o2mania-rs.exe --songs "D:\O2Jam\Music" --difficulty hard --offset -20
>> "%DIST%\README.txt" echo   ojninfo.exe assets\songs\rustymania\rustymania.ojn
>> "%DIST%\README.txt" echo   ojninfo.exe your.ojm --extract .\samples
>> "%DIST%\README.txt" echo.
>> "%DIST%\README.txt" echo Keys: S D F SPACE J K L   ^|   P/Esc pause   ^|   Enter start/back.

powershell -NoProfile -ExecutionPolicy Bypass -Command "Compress-Archive -Path '%DIST%' -DestinationPath 'o2mania-rs-windows-x86_64.zip' -Force"
if errorlevel 1 goto :fail

echo.
echo DONE: %CD%\o2mania-rs-windows-x86_64.zip
echo Unzip anywhere and run o2mania-rs.exe. No VC++ redistributable needed.
exit /b 0

:fail
echo.
echo Build FAILED. See the messages above.
exit /b 1
