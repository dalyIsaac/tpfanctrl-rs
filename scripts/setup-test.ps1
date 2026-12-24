<#
.SYNOPSIS
Installs, updates and uninstalls the packaged program with setup.ps1. For CI: it needs
administrator rights and removes an existing installation.
#>
param([Parameter(Mandatory)][string]$Setup)
$ErrorActionPreference = 'Stop'

$Setup = (Resolve-Path $Setup).Path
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

Invoke-Setup '-SkipPawnIO', '-NoStart'
foreach ($file in 'tpfanctrl.exe', 'LpcThinkpadEC.bin', 'LpcACPIEC.bin') {
    Assert "$file is installed" (Test-Path (Join-Path $target $file))
}

$text = "Active=2`r`nLevel=30 1`r`nLevel=70 7`r`nLog2File=1`r`n"
[IO.File]::WriteAllText($config, $text)
$process = Start-Process $exe -ArgumentList '--demo' -PassThru
Start-Sleep 10
Assert 'the installed program runs' (-not $process.HasExited)

Invoke-Setup '-SkipPawnIO', '-NoStart'
Assert 'updating ends the running program' $process.HasExited
Assert 'it handed the fan back' (Select-String -Path $log -Pattern 'Exit: fan set to' -Quiet)
Assert 'updating keeps the settings' ([IO.File]::ReadAllText($config) -eq $text)

$action = New-ScheduledTaskAction -Execute $exe
[void](Register-ScheduledTask -TaskName tpfanctrl -Action $action)
Invoke-Setup '-Uninstall'
Assert 'the folder is removed' (-not (Test-Path $target))
Assert 'the startup task is removed' (
    -not (Get-ScheduledTask -TaskName tpfanctrl -ErrorAction SilentlyContinue))
