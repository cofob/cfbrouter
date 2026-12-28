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
