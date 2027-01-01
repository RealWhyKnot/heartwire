#!/usr/bin/env pwsh
#Requires -Version 5.1
[CmdletBinding()]
param(
    [Parameter(Mandatory)][ValidateRange(1, 2147483647)][int] $ParentProcessId,
    [Parameter(Mandatory)][ValidateSet('Archive', 'Setup')][string] $Package,
    [Parameter(Mandatory)][string] $File,
    [Parameter(Mandatory)][string] $Staging,
    [Parameter(Mandatory)][string] $Install,
    [Parameter(Mandatory)][string] $Executable,
    [Parameter(Mandatory)][string] $Log,
    [ValidateRange(1, 3600)][int] $WaitTimeoutSeconds = 120
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

function Write-UpdateLog {
    [CmdletBinding()]
    [OutputType([void])]
    param([string] $Path, [string] $Message)

    try {
        $dir = Split-Path -Path $Path -Parent
        if ($dir -and -not (Test-Path -LiteralPath $dir)) {
            $null = New-Item -ItemType Directory -Path $dir -Force
        }
        [IO.File]::AppendAllText($Path, $Message + [Environment]::NewLine)
    } catch [System.IO.IOException], [System.UnauthorizedAccessException], [System.ArgumentException],
    [System.NotSupportedException], [System.Management.Automation.RuntimeException] {
        $null = $_
    }
}

function Wait-ParentProcess {
    [CmdletBinding()]
    [OutputType([void])]
    param([int] $ProcessId, [int] $TimeoutSeconds)

    $parent = Get-Process -Id $ProcessId -ErrorAction SilentlyContinue
    if ($null -eq $parent) {
        return
    }
    try {
        if (-not $parent.WaitForExit($TimeoutSeconds * 1000)) {
            throw "parent process $ProcessId did not exit within $TimeoutSeconds seconds"
        }
    } finally {
        $parent.Dispose()
    }
}

function Copy-UpdateFile {
    [CmdletBinding()]
    [OutputType([void])]
    param([string] $Source, [string] $Destination)

    $attempt = 0
    while ($true) {
        try {
            Get-ChildItem -LiteralPath $Source -Force | Copy-Item -Destination $Destination -Recurse -Force
            return
        } catch [System.IO.IOException], [System.UnauthorizedAccessException],
        [System.Management.Automation.RuntimeException], [System.ArgumentException] {
            $attempt++
            if ($attempt -ge 10) {
                throw
            }
            Start-Sleep -Seconds 1
        }
    }
}

$applied = $false
$parentExited = $false
try {
    try {
        Wait-ParentProcess -ProcessId $ParentProcessId -TimeoutSeconds $WaitTimeoutSeconds
        $parentExited = $true
        if ($Package -eq 'Setup') {
            $start = @{
                FilePath     = $File
                ArgumentList = "/S /D=$Install"
                Wait         = $true
                PassThru     = $true
            }
            $setup = Start-Process @start
            if ($setup.ExitCode -ne 0) {
                throw "setup exited with code $($setup.ExitCode)"
            }
        } else {
            $extracted = Join-Path -Path $Staging -ChildPath 'extracted'
            Expand-Archive -LiteralPath $File -DestinationPath $extracted -Force
            Copy-UpdateFile -Source $extracted -Destination $Install
        }
        $applied = $true
    } catch [System.IO.IOException], [System.UnauthorizedAccessException], [System.ArgumentException],
    [System.InvalidOperationException], [System.ComponentModel.Win32Exception],
    [System.Management.Automation.RuntimeException] {
        Write-UpdateLog -Path $Log -Message 'update apply failed'
        Write-UpdateLog -Path $Log -Message ($_ | Out-String)
    }
} finally {
    if ($parentExited) {
        try {
            Start-Process -FilePath $Executable -WorkingDirectory $Install
        } catch [System.IO.IOException], [System.UnauthorizedAccessException], [System.ArgumentException],
        [System.InvalidOperationException], [System.ComponentModel.Win32Exception],
        [System.Management.Automation.RuntimeException] {
            Write-UpdateLog -Path $Log -Message ($_ | Out-String)
        }
    }
    Remove-Item -LiteralPath $Staging -Recurse -Force -ErrorAction SilentlyContinue
}
if (-not $applied) {
    exit 1
}
exit 0
