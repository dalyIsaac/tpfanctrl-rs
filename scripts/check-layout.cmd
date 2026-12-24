@echo off
rem Compiles driver\tests\layout.c against the installed Windows Driver Kit.
setlocal enabledelayedexpansion
set "KITS=%ProgramFiles(x86)%\Windows Kits\10\Include"
for /d %%d in ("%KITS%\*") do if exist "%%d\km\ntifs.h" set "INC=%%d"
if not defined INC (
    echo No Windows Driver Kit found in %KITS%
    exit /b 1
)
echo Using %INC%
for /f "usebackq delims=" %%i in (`"%ProgramFiles(x86)%\Microsoft Visual Studio\Installer\vswhere.exe" -latest -products * -property installationPath`) do set "VS=%%i"
call "%VS%\VC\Auxiliary\Build\vcvars64.bat" >nul || exit /b 1
cl /nologo /c /W3 /WX /kernel /D_AMD64_ /DAMD64 /D_WIN64 /D_WIN32_WINNT=0x0A00 /DNTDDI_VERSION=0x0A000000 ^
    /I"%INC%\km" /I"%INC%\shared" /I"%INC%\km\crt" /Fo"%TEMP%\layout.obj" "%~dp0..\driver\tests\layout.c"
