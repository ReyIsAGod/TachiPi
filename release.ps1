<#
.SYNOPSIS
    Cut a TachiPi release: asks for a version number, then dispatches the
    Release workflow with that explicit version:
        gh workflow run release.yml -f version=<x.y.z>

    The workflow's tag job bumps Cargo.toml/Cargo.lock, commits, tags
    v<version>, and the tag build then compiles and publishes the
    GitHub Release for all platforms.

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File .\release.ps1

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File .\release.ps1 -Version 3.15.0
#>
param(
    [string]$Version
)

$ErrorActionPreference = "Stop"

# Run gh from the repo root (the folder this script lives in) so the
# repository is inferred from the git remote, wherever it was launched from.
Set-Location -LiteralPath $PSScriptRoot

if (-not (Get-Command gh -ErrorAction SilentlyContinue)) {
    Write-Error "GitHub CLI (gh) not found on PATH. Install it from https://cli.github.com/ and run 'gh auth login' first."
    exit 1
}

while ([string]::IsNullOrWhiteSpace($Version)) {
    $Version = Read-Host "Enter the version number to release (e.g. 3.15.0)"
    if ([string]::IsNullOrWhiteSpace($Version)) {
        Write-Host "No version entered - cancelling."
        exit 1
    }
}

# Accept "v3.15.0" as well as "3.15.0"; the workflow input wants bare x.y.z.
$Version = $Version.Trim().TrimStart('v', 'V')

if ($Version -notmatch '^\d+\.\d+\.\d+$') {
    Write-Error "Invalid version '$Version'. Expected the form x.y.z (e.g. 3.15.0)."
    exit 1
}

Write-Host "Dispatching Release workflow with version=$Version ..."
gh workflow run release.yml -f "version=$Version"
if ($LASTEXITCODE -ne 0) {
    Write-Error "gh workflow run failed (exit code $LASTEXITCODE)."
    exit $LASTEXITCODE
}

Write-Host ""
Write-Host "Release workflow dispatched for v$Version."
Write-Host "Watch it with:  gh run list --limit 3"
Write-Host "Release page:   https://github.com/ReyIsAGod/TachiPi/releases/tag/v$Version"
