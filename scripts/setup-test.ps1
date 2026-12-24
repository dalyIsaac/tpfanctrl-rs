<#
.SYNOPSIS
Installs, updates and uninstalls the packaged program with setup.ps1. For CI: it needs
administrator rights and removes an existing installation.
#>
param([Parameter(Mandatory)][string]$Setup)
$ErrorActionPreference = 'Stop'

# A copy, as the test changes it.
$release = Join-Path ([IO.Path]::GetTempPath()) 'setup-test'
Remove-Item $release -Recurse -Force -ErrorAction SilentlyContinue
Copy-Item (Split-Path (Resolve-Path $Setup)) $release -Recurse
$Setup = Join-Path $release 'setup.ps1'
$target = Join-Path $env:ProgramFiles 'tpfanctrl'
$exe = Join-Path $target 'tpfanctrl.exe'
$config = Join-Path $target 'TPFanControl.ini'
$log = Join-Path $target 'TPFanControl.log'

function Invoke-Setup([string[]]$Arguments) {
    powershell -NoProfile -ExecutionPolicy Bypass -File $Setup @Arguments | Out-Host
    if ($LASTEXITCODE -ne 0) { throw "setup.ps1 $Arguments ended with code $LASTEXITCODE" }
}
function Assert($What, $Condition) {
    if (-not $Condition) { throw "failed: $What" }
    Write-Host "ok: $What"
}

$text = "Active=2`r`nLevel=30 1`r`nLevel=70 7`r`nLog2File=1`r`n"
$newConfig = Join-Path $release 'TPFanControl.ini'
[IO.File]::WriteAllText($newConfig, $text)
Invoke-Setup '-SkipPawnIO', '-NoStart'
Assert 'settings next to setup.ps1 are copied' ([IO.File]::ReadAllText($config) -eq $text)
foreach ($file in 'tpfanctrl.exe', 'LpcThinkpadEC.bin', 'LpcACPIEC.bin') {
    Assert "$file is installed" (Test-Path (Join-Path $target $file))
}

$process = Start-Process $exe -ArgumentList '--demo' -PassThru
Start-Sleep 10
Assert 'the installed program runs' (-not $process.HasExited)

[IO.File]::WriteAllText($newConfig, 'Active=0')
$module = Join-Path $target 'LpcACPIEC.bin'
[IO.File]::WriteAllText($module, 'old')
$action = New-ScheduledTaskAction -Execute $exe -Argument '"--demo" "--minimized"'
$settings = New-ScheduledTaskSettingsSet -Disable
[void](Register-ScheduledTask -TaskName tpfanctrl -Action $action -Settings $settings)
Invoke-Setup '-SkipPawnIO', '-Startup'
Assert 'updating ends the running program' $process.HasExited
Assert 'it handed the fan back' (Select-String -Path $log -Pattern 'Exit: fan set to' -Quiet)
Assert 'updating keeps the settings' ([IO.File]::ReadAllText($config) -eq $text)
Assert 'updating replaces files' (
    (Get-FileHash $module).Hash -eq (Get-FileHash (Join-Path $release 'LpcACPIEC.bin')).Hash)
$arguments = (Get-ScheduledTask -TaskName tpfanctrl).Actions[0].Arguments
Assert 'updating keeps the startup task' ($arguments -eq '"--demo" "--minimized"')
Assert 'the startup task is enabled' (
    (Get-ScheduledTask -TaskName tpfanctrl).State -ne 'Disabled')
Start-Sleep 10
$running = Get-CimInstance Win32_Process -Filter "Name='tpfanctrl.exe'"
Assert 'it starts with the options of the task' ($running.CommandLine -like '*--demo*--minimized*')

# The installed copy, from its own folder.
$Setup = Join-Path $target 'setup.ps1'
Push-Location $target
Invoke-Setup '-Uninstall'
Pop-Location
Remove-Item $release -Recurse -Force
Assert 'the folder is removed' (-not (Test-Path $target))
Assert 'the startup task is removed' (
    -not (Get-ScheduledTask -TaskName tpfanctrl -ErrorAction SilentlyContinue))
