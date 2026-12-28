[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

function Invoke-External {
    param(
        [Parameter(Mandatory = $true)][string]$FilePath,
        [Parameter(Mandatory = $true)][string[]]$Arguments
    )

    & $FilePath @Arguments
    if ($LASTEXITCODE -ne 0) {
        throw "Command failed with exit code $LASTEXITCODE`: $FilePath $($Arguments -join ' ')"
    }
}

$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$version = $env:VERSION
if ([string]::IsNullOrWhiteSpace($version) -or $version -notmatch '^\d+\.\d+\.\d+$') {
    throw 'Set VERSION to a numeric X.Y.Z release version before building Windows installers.'
}

$agentPath = Join-Path $repoRoot 'target/release/cfbrouter-agent.exe'
$desktopPath = Join-Path $repoRoot 'desktop/target/release/cfbrouter-desktop.exe'
foreach ($inputPath in @($agentPath, $desktopPath)) {
    if (-not (Test-Path -LiteralPath $inputPath -PathType Leaf)) {
        throw "Installer input was not found: $inputPath. Build both release binaries first."
    }
}

$dotnet = Get-Command dotnet -ErrorAction SilentlyContinue
if ($null -eq $dotnet) {
    throw 'The .NET SDK is required to run the pinned WiX command-line tool.'
}

$distDirectory = Join-Path $repoRoot 'dist'
New-Item -ItemType Directory -Force -Path $distDirectory | Out-Null
$msiPath = Join-Path $distDirectory "cfbrouter-$version-x64.msi"
$setupPath = Join-Path $distDirectory "cfbrouter-$version-setup-x64.exe"
$msiSource = Join-Path $PSScriptRoot 'windows/cfbrouter.wxs'
$bundleSource = Join-Path $PSScriptRoot 'windows/cfbrouter-bundle.wxs'
$wixVersion = '7.0.1'
$workDirectory = Join-Path ([System.IO.Path]::GetTempPath()) "cfbrouter-wix-$([Guid]::NewGuid().ToString('N'))"
$toolDirectory = Join-Path $workDirectory 'tools'
$wixExe = Join-Path $toolDirectory 'wix.exe'

New-Item -ItemType Directory -Force -Path $toolDirectory | Out-Null
Push-Location $workDirectory
try {
    Invoke-External $dotnet.Source @('tool', 'install', '--tool-path', $toolDirectory, 'wix', '--version', $wixVersion)
    Invoke-External $wixExe @('extension', 'add', "WixToolset.BootstrapperApplications.wixext/$wixVersion")

    Invoke-External $wixExe @(
        'build', '-arch', 'x64',
        '-d', "Version=$version",
        '-d', "AgentExe=$agentPath",
        '-d', "DesktopExe=$desktopPath",
        '-pdbtype', 'none',
        '-o', $msiPath,
        $msiSource
    )

    Invoke-External $wixExe @(
        'build', '-arch', 'x64',
        '-ext', "WixToolset.BootstrapperApplications.wixext/$wixVersion",
        '-d', "Version=$version",
        '-d', "MsiPath=$msiPath",
        '-pdbtype', 'none',
        '-o', $setupPath,
        $bundleSource
    )
}
finally {
    Pop-Location
    Remove-Item -LiteralPath $workDirectory -Recurse -Force -ErrorAction SilentlyContinue
}

foreach ($outputPath in @($msiPath, $setupPath)) {
    if (-not (Test-Path -LiteralPath $outputPath -PathType Leaf) -or (Get-Item -LiteralPath $outputPath).Length -eq 0) {
        throw "Installer output was not created: $outputPath"
    }
}

Write-Output $msiPath
Write-Output $setupPath
