# Run on a clean Windows CI host. Exercise the dialogs a double-click opens.
$ErrorActionPreference = 'Stop'
$msi = (Get-Item 'dist/*.msi').FullName
$desktop = Join-Path $env:LOCALAPPDATA 'cfbrouter/cfbrouter-desktop.exe'
if (Test-Path $desktop) { throw 'cfbrouter is already installed' }

Add-Type @'
using System;
using System.Runtime.InteropServices;
public static class SetupDialog {
    private delegate bool EnumCallback(IntPtr hwnd, IntPtr param);
    [DllImport("user32.dll")]
    private static extern bool EnumWindows(EnumCallback callback, IntPtr param);
    [DllImport("user32.dll")]
    private static extern uint GetWindowThreadProcessId(IntPtr window, out uint pid);
    public static IntPtr Button(uint processId, string caption) {
        IntPtr button = IntPtr.Zero;
        EnumWindows((window, _) => {
            uint owner;
            GetWindowThreadProcessId(window, out owner);
            if (owner == processId)
                button = FindWindowEx(window, IntPtr.Zero, "Button", caption);
            return button == IntPtr.Zero;
        }, IntPtr.Zero);
        return button;
    }
    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    public static extern IntPtr FindWindowEx(IntPtr parent, IntPtr after, string cls, string name);
    [DllImport("user32.dll")]
    public static extern bool PostMessageW(IntPtr window, int message, int w, int l);
    [DllImport("user32.dll")]
    public static extern int SendMessageW(IntPtr window, int message, int w, int l);
    [DllImport("shell32.dll", CharSet = CharSet.Unicode)]
    public static extern uint ExtractIconEx(string file, int index, IntPtr large, IntPtr small, uint count);
}
'@

function Find-SetupButton([string]$Caption) {
    $deadline = [DateTime]::UtcNow.AddSeconds(35)
    while ([DateTime]::UtcNow -lt $deadline -and !$process.HasExited) {
        $button = [SetupDialog]::Button($process.Id, $Caption)
        if ($button -ne 0) { return $button }
        Start-Sleep -Milliseconds 150
    }
    throw "Missing setup button $Caption"
}

function Invoke-SetupButton([string]$Caption) {
    $button = Find-SetupButton $Caption
    if (![SetupDialog]::PostMessageW($button, 0x00F5, 0, 0)) { throw "Cannot click $Caption" }
}

foreach ($cancel in @($true, $false)) {
    $log = Join-Path $env:RUNNER_TEMP "cfbrouter-dialogs-$cancel.log"
    $process = Start-Process msiexec.exe -PassThru -ArgumentList "/i `"$msi`" /norestart /l*v `"$log`""
    try {
        $null = Find-SetupButton '&Install'
        Write-Host "Installation awaiting user confirmation (cancel=$cancel)"
        if (Test-Path $desktop) { throw 'Installed without confirmation' }
        if ($cancel) {
            Invoke-SetupButton 'Cancel'
            $expected = 1602
        } else {
            Invoke-SetupButton '&Install'
            $launch = Find-SetupButton '&Launch cfbrouter'
            if ([SetupDialog]::SendMessageW($launch, 0x00F0, 0, 0) -ne 1) { throw 'Launch not checked' }
            Invoke-SetupButton '&Launch cfbrouter'
            Invoke-SetupButton '&Finish'
            $expected = 0
        }
        if (!$process.WaitForExit(30000) -or $process.ExitCode -ne $expected) {
            throw "Unexpected MSI exit $($process.ExitCode)"
        }
        if ((Test-Path $desktop) -eq $cancel) { throw 'Unexpected installation state' }
    } catch {
        Get-Content $log -Tail 65
        throw
    }
}
foreach ($file in @($desktop, (Get-Item 'dist/*-setup-x64.exe').FullName)) {
    if (![SetupDialog]::ExtractIconEx($file, -1, 0, 0, 0)) { throw "No icon resource in $file" }
}
$remove = Start-Process msiexec.exe -Wait -PassThru -ArgumentList "/x `"$msi`" /qn /norestart"
if ($remove.ExitCode -ne 0 -or (Test-Path $desktop)) { throw 'Cleanup failed' }
