<#
.SYNOPSIS
Starts the real program with a simulated laptop, checks window and tray icon, takes a screenshot,
and ends it the way Windows does at logoff.
#>
param(
    [Parameter(Mandatory)][string]$Exe,
    [string]$Screenshot
)
$ErrorActionPreference = 'Stop'

Add-Type -AssemblyName System.Drawing
Add-Type @'
using System;
using System.Runtime.InteropServices;
public static class Native {
    [StructLayout(LayoutKind.Sequential)] public struct Rect { public int L, T, R, B; }
    [StructLayout(LayoutKind.Sequential)] public struct IconId {
        public int Size; public IntPtr Window; public int Id; public Guid Guid;
    }
    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    public static extern IntPtr FindWindow(string cls, string title);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr window);
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr window);
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr window, out Rect rect);
    [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
    [DllImport("user32.dll")]
    public static extern IntPtr SendMessage(IntPtr window, int message, IntPtr w, IntPtr l);
    [DllImport("user32.dll")]
    public static extern bool PostMessage(IntPtr window, int message, IntPtr w, IntPtr l);
    [DllImport("shell32.dll")] static extern int Shell_NotifyIconGetRect(ref IconId id, out Rect rect);
    public static int IconRect(IntPtr window, out Rect rect) {
        var id = new IconId { Window = window, Id = 1 };
        id.Size = Marshal.SizeOf(id);
        return Shell_NotifyIconGetRect(ref id, out rect);
    }
}
'@
[void][Native]::SetProcessDPIAware()

function Wait-Until($What, [scriptblock]$Condition) {
    foreach ($i in 1..60) {
        if (& $Condition) { Write-Host "ok: $What"; return }
        if ($process.HasExited) { throw "Program ended with code $($process.ExitCode)" }
        Start-Sleep -Milliseconds 500
    }
    throw "Timed out waiting: $What"
}

$config = Join-Path ([IO.Path]::GetTempPath()) 'smoke.ini'
Set-Content $config "Active=2`nCycle=1`nLevel=30 1`nLevel=50 3`nLevel=70 7`nLevel2=40 1`nLog2File=1`n"
$log = Join-Path (Split-Path (Resolve-Path $Exe)) 'TPFanControl.log'

function Start-Demo {
    Remove-Item $log -ErrorAction SilentlyContinue
    $script:process = Start-Process $Exe -ArgumentList '--demo', '--config', "`"$config`"" -PassThru
}

function Assert-CleanExit($How) {
    if (-not $process.WaitForExit(15000)) {
        Get-Content $log
        throw "${How}: program did not end"
    }
    if ($process.ExitCode -ne 0) { throw "${How}: exit code $($process.ExitCode)" }
    if (-not (Select-String -Path $log -Pattern 'Exit: fan set to' -Quiet)) {
        Get-Content $log
        throw "${How}: the fan was not handed back"
    }
    Write-Host "ok: $How hands the fan back"
}

Start-Demo
try {
    $toggle = [IntPtr]0x400                     # NIN_SELECT, as sent by a click on the icon
    $message = 0x8000                           # WM_APP
    Wait-Until 'window is visible' {
        $script:window = [Native]::FindWindow([NullString]::Value, 'tpfanctrl')
        $window -ne 0 -and [Native]::IsWindowVisible($window)
    }
    Wait-Until 'tray window exists' {
        $script:tray = [Native]::FindWindow('tpfanctrl-tray', [NullString]::Value)
        $tray -ne 0
    }
    if (Get-Process explorer -ErrorAction SilentlyContinue) {
        $rect = New-Object Native+Rect
        Wait-Until 'tray icon is registered' { [Native]::IconRect($tray, [ref]$rect) -eq 0 }
    }
    else { Write-Host 'skipped: no Explorer, so no notification area' }

    Start-Sleep 25                              # let the charts fill
    if ($Screenshot) {
        [void][Native]::SetForegroundWindow($window)
        Start-Sleep 1
        $r = New-Object Native+Rect
        [void][Native]::GetWindowRect($window, [ref]$r)
        $bitmap = New-Object Drawing.Bitmap ($r.R - $r.L), ($r.B - $r.T)
        $graphics = [Drawing.Graphics]::FromImage($bitmap)
        $graphics.CopyFromScreen($r.L, $r.T, 0, 0, $bitmap.Size)
        $bitmap.Save((Join-Path (Get-Location) $Screenshot))
    }

    [void][Native]::PostMessage($tray, $message, [IntPtr]::Zero, $toggle)
    Wait-Until 'clicking the icon hides the window' { -not [Native]::IsWindowVisible($window) }
    [void][Native]::PostMessage($tray, $message, [IntPtr]::Zero, $toggle)
    Wait-Until 'clicking it again shows the window' { [Native]::IsWindowVisible($window) }
    [void][Native]::PostMessage($window, 0x10, [IntPtr]::Zero, [IntPtr]::Zero)   # WM_CLOSE
    Wait-Until 'closing the window only hides it' { -not [Native]::IsWindowVisible($window) }

    [void][Native]::PostMessage($tray, $message, [IntPtr]::Zero, $toggle)
    Wait-Until 'window is back' { [Native]::IsWindowVisible($window) }
    taskkill /PID $process.Id
    Wait-Until 'taskkill without /F does the same' { -not [Native]::IsWindowVisible($window) }

    [void][Native]::SendMessage($tray, 0x16, [IntPtr]1, [IntPtr]::Zero)          # WM_ENDSESSION
    Assert-CleanExit 'logoff'

    # gpui has a window of its own that ends the process at logoff. Ours may be told later.
    # Without that window, gpui cannot end the program any more.
    foreach ($case in @(
            @{ How = 'logoff, gpui first'; Message = 0x16; Classes = @('Zed::PlatformWindow') },
            @{ How = 'closing all windows'; Message = 0x10
                Classes = @('Zed::PlatformWindow', 'tpfanctrl-tray') })) {
        Start-Demo
        Wait-Until 'fan is controlled' {
            (Test-Path $log) -and (Select-String -Path $log -Pattern 'Smart: fan set' -Quiet)
        }
        foreach ($class in $case.Classes) {
            $target = [Native]::FindWindow($class, [NullString]::Value)
            if ($target -eq 0) { throw "No window of class $class" }
            [void][Native]::SendMessage($target, $case.Message, [IntPtr]1, [IntPtr]::Zero)
        }
        Assert-CleanExit $case.How
    }

    Start-Demo
    Wait-Until 'fan is controlled' {
        (Test-Path $log) -and (Select-String -Path $log -Pattern 'Smart: fan set' -Quiet)
    }
    $tray = [Native]::FindWindow('tpfanctrl-tray', [NullString]::Value)
    [void][Native]::PostMessage($tray, $message, [IntPtr]::Zero, [IntPtr]0x7B)   # WM_CONTEXTMENU
    Wait-Until 'the menu of the icon opens' {
        [Native]::FindWindow('#32768', [NullString]::Value) -ne 0
    }
    foreach ($key in 0x26, 0x0D) {              # Up, to the last item, and Enter
        [void][Native]::PostMessage($tray, 0x100, [IntPtr]$key, [IntPtr]::Zero)  # WM_KEYDOWN
    }
    Assert-CleanExit 'Exit in the menu of the icon'
}
finally {
    if (-not $process.HasExited) { $process.Kill(); $process.WaitForExit() }
    Remove-Item $log -ErrorAction SilentlyContinue
}

function Start-Watchdog([byte]$State) {
    $info = New-Object Diagnostics.ProcessStartInfo $Exe, '--watchdog'
    $info.UseShellExecute = $false
    $info.RedirectStandardInput = $true
    $watchdog = [Diagnostics.Process]::Start($info)
    $watchdog.StandardInput.BaseStream.WriteByte($State)
    $watchdog.StandardInput.Close()
    $watchdog
}
$watchdog = Start-Watchdog 0
if (-not $watchdog.WaitForExit(10000)) { $watchdog.Kill(); throw 'Watchdog did not end' }
if ($watchdog.ExitCode -ne 0) { throw "Watchdog exit code $($watchdog.ExitCode)" }
Write-Host 'ok: watchdog ends if the fan was handed back'
$watchdog = Start-Watchdog 1
if ($watchdog.WaitForExit(4000)) { throw 'Watchdog gave up although it cannot have reached a fan' }
$watchdog.Kill()
Write-Host 'ok: watchdog keeps trying if the fan was not handed back'
