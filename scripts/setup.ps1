<#
.SYNOPSIS
Installs or updates tpfanctrl in "Program Files", or removes it.
.DESCRIPTION
Run it from the folder to which the release was extracted. It asks for administrator rights,
installs PawnIO with winget if it is missing, copies the program and starts it. An existing
TPFanControl.ini is kept.
.PARAMETER Startup
Also start tpfanctrl, minimized, when you log on.
.PARAMETER NoStart
Do not start the program afterwards.
.PARAMETER SkipPawnIO
Do not check for PawnIO.
.PARAMETER Uninstall
Remove the program, its settings and its startup task. PawnIO stays, as others may use it.
.PARAMETER Relaunched
Used by the script itself when it asks for administrator rights.
#>
param(
    [switch]$Startup,
    [switch]$NoStart,
    [switch]$SkipPawnIO,
    [switch]$Uninstall,
    [switch]$Relaunched
)
$ErrorActionPreference = 'Stop'

$target = Join-Path ([Environment]::GetFolderPath('ProgramFiles')) 'tpfanctrl'
$exe = Join-Path $target 'tpfanctrl.exe'
$files = 'tpfanctrl.exe', 'LpcThinkpadEC.bin', 'LpcACPIEC.bin', 'setup.ps1', 'README.md', 'LICENSE',
    'README-PawnIO-modules.md', 'LICENSE-PawnIO-modules.txt'

function Test-Administrator {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    ([Security.Principal.WindowsPrincipal]$identity).IsInRole(
        [Security.Principal.WindowsBuiltInRole]::Administrator)
}

function Test-PawnIO { Test-Path 'HKLM:\SYSTEM\CurrentControlSet\Services\PawnIO' }

function Install-PawnIO {
    if (Test-PawnIO) { return }
    Write-Host 'Installing PawnIO'
    if (Get-Command winget -ErrorAction SilentlyContinue) {
        winget install --id namazso.PawnIO --exact --source winget | Out-Host
    }
    if (-not (Test-PawnIO)) {
        throw 'PawnIO is not installed. Install it from https://pawnio.eu and run this again.'
    }
}

# Asks the program to exit. It is never killed, as it has to hand the fan back to the firmware.
function Stop-Tpfanctrl {
    if (-not (Get-Process tpfanctrl -ErrorAction SilentlyContinue)) { return }
    Write-Host 'Waiting for the running tpfanctrl to exit'
    Add-Type -Namespace Setup -Name Native -MemberDefinition @'
[DllImport("user32.dll", CharSet = CharSet.Unicode)]
public static extern IntPtr FindWindow(string cls, string title);
[DllImport("user32.dll")]
public static extern bool PostMessage(IntPtr window, int message, IntPtr w, IntPtr l);
'@
    foreach ($i in 1..60) {
        $tray = [Setup.Native]::FindWindow('tpfanctrl-tray', [NullString]::Value)
        if ($tray -ne [IntPtr]::Zero) {
            [void][Setup.Native]::PostMessage($tray, 0x10, [IntPtr]::Zero, [IntPtr]::Zero)  # WM_CLOSE
        }
        Start-Sleep -Milliseconds 500
        # This includes the watchdog, which has the same name.
        if (-not (Get-Process tpfanctrl -ErrorAction SilentlyContinue)) { return }
    }
    throw 'tpfanctrl is still running. Exit it with the menu of its tray icon and run this again.'
}

function Install-Tpfanctrl {
    if ($PSScriptRoot -eq $target) {
        throw 'Run the setup.ps1 of the release you want to install, not the installed one.'
    }
    foreach ($file in $files) {
        if (-not (Test-Path -LiteralPath (Join-Path $PSScriptRoot $file))) {
            throw "$file is missing. Extract the whole release and run the setup.ps1 in it."
        }
    }
    if (Get-Service TPFanControl -ErrorAction SilentlyContinue) {
        throw 'TPFanControl is installed as a service. The README describes how to remove it.'
    }
    if (-not $SkipPawnIO) { Install-PawnIO }

    Stop-Tpfanctrl
    [void](New-Item -ItemType Directory -Force $target)
    foreach ($file in $files) {
        Copy-Item -LiteralPath (Join-Path $PSScriptRoot $file) -Destination $target -Force
    }
    Write-Host "Installed in $target"

    if ($Startup) {
        # It confirms this in a message box.
        $process = Start-Process $exe -ArgumentList '--install-startup', '--minimized' -Wait -PassThru
        if ($process.ExitCode -ne 0) { throw 'Could not set up starting at logon.' }
    }
    if (-not $NoStart) { Start-Process $exe -WorkingDirectory $target }
}

function Uninstall-Tpfanctrl {
    Stop-Tpfanctrl
    Get-ScheduledTask -TaskPath '\' -TaskName tpfanctrl -ErrorAction SilentlyContinue |
        Unregister-ScheduledTask -Confirm:$false
    # A folder in use as the current one cannot be deleted.
    Set-Location ([Environment]::SystemDirectory)
    if (Test-Path -LiteralPath $target) { Remove-Item -LiteralPath $target -Recurse -Force }
    Write-Host "Removed $target. PawnIO can be removed in the Windows settings."
}

if (-not (Test-Administrator)) {
    if ($Relaunched) { throw 'Administrator rights are required.' }
    $arguments = '-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', "`"$PSCommandPath`"", '-Relaunched'
    foreach ($name in 'Startup', 'NoStart', 'SkipPawnIO', 'Uninstall') {
        if ($PSBoundParameters[$name]) { $arguments += "-$name" }
    }
    $shell = (Get-Process -Id $PID).Path
    $process = Start-Process $shell -ArgumentList $arguments -Verb RunAs -Wait -PassThru
    exit $process.ExitCode
}

$code = 0
try {
    if ($Uninstall) { Uninstall-Tpfanctrl } else { Install-Tpfanctrl }
}
catch {
    Write-Host "Error: $_" -ForegroundColor Red
    $code = 1
}
# The new window would close before anyone could read it.
if ($Relaunched) { [void](Read-Host 'Press Enter to close') }
exit $code
