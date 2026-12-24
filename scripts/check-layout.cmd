@echo off
rem Compiles driver\tests\layout.c against the Windows Driver Kit headers.
rem Usage: check-layout.cmd [WDK include directory, the one that contains "km"]
rem Without an argument it uses the installed WDK.
setlocal enabledelayedexpansion
set "KITS=%ProgramFiles(x86)%\Windows Kits\10\Include"
for /d %%d in ("%KITS%\*") do (
    if exist "%%d\shared\ntdef.h" set "SDK=%%d"
    if exist "%%d\km\ntifs.h" set "WDK=%%d"
)
if not "%~1"=="" set "WDK=%~f1"
if not defined SDK (
    echo No Windows SDK found in !KITS!
    exit /b 1
)
if not exist "!WDK!\km\ntifs.h" (
    echo No Windows Driver Kit found
    exit /b 1
)
echo SDK: !SDK!
echo WDK: !WDK!
for /f "usebackq delims=" %%i in (`"%ProgramFiles(x86)%\Microsoft Visual Studio\Installer\vswhere.exe" -latest -products * -property installationPath`) do set "VS=%%i"
call "!VS!\VC\Auxiliary\Build\vcvars64.bat" >nul || exit /b 1
cl /nologo /c /W3 /WX /kernel /D_AMD64_ /DAMD64 /D_WIN64 /D_WIN32_WINNT=0x0A00 /DNTDDI_VERSION=0x0A000000 ^
    /I"!WDK!\km" /I"!WDK!\shared" /I"!SDK!\shared" /I"!WDK!\km\crt" /Fo"%TEMP%\layout.obj" "%~dp0..\driver\tests\layout.c"
if errorlevel 1 exit /b 1
echo Driver structures match the WDK
