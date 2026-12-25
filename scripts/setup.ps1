<#
.SYNOPSIS
Installs or updates tpfanctrl in "Program Files", or removes it.
.DESCRIPTION
Run it from the folder to which the release was extracted. It asks for administrator rights,
installs PawnIO with winget if it is missing, copies the program and starts it. An installed
TPFanControl.ini is kept; otherwise one next to this script is copied. An existing startup task is
kept, too, and the program is started with its options.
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

# The current directory of a process cannot be deleted. Set-Location does not change this one.
[Environment]::CurrentDirectory = [Environment]::SystemDirectory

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

# The task that starts the installed program at logon, if there is one.
function Get-StartupTask {
    Get-ScheduledTask -TaskPath '\' -TaskName tpfanctrl -ErrorAction SilentlyContinue |
        Where-Object { $_.Actions[0].Execute -eq $exe }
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
    $config = Join-Path $PSScriptRoot 'TPFanControl.ini'
    if (Test-Path -LiteralPath $config) {
        # If saving was interrupted, there is only the second, which the program restores.
        $installed = 'TPFanControl.ini', 'TPFanControl.ini.tmp-old' |
            Where-Object { Test-Path -LiteralPath (Join-Path $target $_) }
        if ($installed) {
            Write-Host 'Kept the installed TPFanControl.ini, not the one next to setup.ps1'
        }
        else {
            Copy-Item -LiteralPath $config -Destination $target
            Write-Host 'Copied your TPFanControl.ini'
        }
    }
    Write-Host "Installed in $target"

    # Creating the task again would lose options such as --force.
    $task = Get-StartupTask
    if ($Startup -and $task) {
        [void]($task | Enable-ScheduledTask)
        Write-Host "Kept the existing startup task, for the user $($task.Principal.UserId)"
    }
    elseif ($Startup) {
        # It confirms this in a message box.
        $process = Start-Process $exe -ArgumentList '--install-startup', '--minimized' -Wait -PassThru
        if ($process.ExitCode -ne 0) { throw 'Could not set up starting at logon.' }
    }
    if (-not $NoStart) {
        $start = @{ FilePath = $exe; WorkingDirectory = $target }
        if ($task -and $task.Actions[0].Arguments) { $start.ArgumentList = $task.Actions[0].Arguments }
        Start-Process @start
    }
}

function Uninstall-Tpfanctrl {
    Stop-Tpfanctrl
    Get-ScheduledTask -TaskPath '\' -TaskName tpfanctrl -ErrorAction SilentlyContinue |
        Unregister-ScheduledTask -Confirm:$false
    if (Test-Path -LiteralPath $target) {
        Set-Location ([Environment]::SystemDirectory)
        Get-ChildItem -LiteralPath $target -Force | Remove-Item -Recurse -Force
        try { Remove-Item -LiteralPath $target -Force }
        catch { Write-Host "The empty folder $target is in use. You can delete it later." }
    }
    Write-Host 'Removed tpfanctrl. PawnIO can be removed in the Windows settings.'
}

if (-not (Test-Administrator)) {
    if ($Relaunched) { throw 'Administrator rights are required.' }
    $arguments = '-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', "`"$PSCommandPath`"", '-Relaunched'
    foreach ($name in 'Startup', 'NoStart', 'SkipPawnIO', 'Uninstall') {
        if ($PSBoundParameters[$name]) { $arguments += "-$name" }
    }
    $shell = (Get-Process -Id $PID).Path
    $process = Start-Process $shell -ArgumentList $arguments -Verb RunAs -PassThru `
        -WorkingDirectory ([Environment]::SystemDirectory)
    # Not -Wait, which could also wait for the tpfanctrl that it starts.
    $process.WaitForExit()
    exit $process.ExitCode
}

$code = 0
try {
    if (-not [Environment]::Is64BitProcess) {
        throw 'This is a 32-bit PowerShell, which has another "Program Files". Use the 64-bit one.'
    }
    if ($Uninstall) { Uninstall-Tpfanctrl } else { Install-Tpfanctrl }
}
catch {
    Write-Host "Error: $_" -ForegroundColor Red
    $code = 1
}
# The new window would close before anyone could read it.
if ($Relaunched) { [void](Read-Host 'Press Enter to close') }
exit $code
