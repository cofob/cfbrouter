# Only for an isolated CI runner with no existing cfbrouter installation.
$ErrorActionPreference = 'Stop'
$setup = (Get-Item 'dist/*-setup-x64.exe').FullName
$agent = Join-Path $env:LOCALAPPDATA 'cfbrouter/cfbrouter-agent.exe'
if (Test-Path $agent) { throw 'cfbrouter is already installed' }

function Invoke-Setup([string]$Action) {
    $process = Start-Process -FilePath $setup -Wait -PassThru -ArgumentList "/$Action /quiet"
    if ($process.ExitCode -ne 0) {
        throw "$Action failed with exit code $($process.ExitCode)"
    }
}

Invoke-Setup install
try {
    & $agent --help
    if ($LASTEXITCODE -ne 0) { throw 'Installed agent failed to start' }
    if (-not (Test-Path "$env:LOCALAPPDATA/cfbrouter/cfbrouter-desktop.exe")) { throw 'Desktop executable missing' }
}
finally {
    Invoke-Setup uninstall
}
if (Test-Path $agent) { throw 'Uninstall left the agent installed' }

# Exercise the exact MSI route used by the desktop updater, including removal
# of the previous per-user registration.
function Install-Msi([string]$Path) {
    $file = (Get-Item $Path).FullName
    $log = Join-Path $env:RUNNER_TEMP 'cfbrouter-upgrade.log'
    $process = Start-Process msiexec.exe -Wait -PassThru -ArgumentList "/i `"$file`" /qn /norestart /l*v `"$log`""
    if ($process.ExitCode -ne 0) {
        Get-Content $log -Tail 30
        throw "MSI installation failed with exit code $($process.ExitCode)"
    }
}

function Get-Registration {
    Get-ItemProperty 'HKCU:/Software/Microsoft/Windows/CurrentVersion/Uninstall/*' |
        Where-Object { $_.DisplayName -eq 'cfbrouter' }
}

Install-Msi 'upgrade-fixture/*.msi'
$previous = @(Get-Registration)
if ($previous.Count -ne 1) { throw 'Expected a single MSI installation before upgrade' }
Install-Msi 'dist/*.msi'
try {
    $current = @(Get-Registration)
    if ($current.Count -ne 1 -or $current[0].PSChildName -eq $previous[0].PSChildName) {
        throw 'Upgrade did not replace the previous MSI registration'
    }
    & $agent settings --json | ConvertFrom-Json | Out-Null
    if ($LASTEXITCODE -ne 0) { throw 'Upgraded agent could not load settings' }
}
finally {
    Invoke-Setup uninstall
}
if ((Test-Path $agent) -or (Get-Registration)) { throw 'Uninstall left files or registrations' }
