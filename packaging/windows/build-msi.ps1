# Builds dist\Skie-<version>-x86_64.msi with cargo-wix and optionally signs it.
#
#   cargo install cargo-wix --locked      # also needs the WiX 3 toolset on PATH
#   .\packaging\windows\build-msi.ps1
#
# Optional signing (skipped when unset):
#   $env:WINDOWS_CERTIFICATE_PFX_BASE64 / $env:WINDOWS_CERTIFICATE_PASSWORD   Authenticode cert
#
# NOTE: Skie cannot talk to Podman on Windows until skie-podman gains a named-pipe transport
# (see PLAN.md). This script exists so the installer is ready when that lands.
$ErrorActionPreference = 'Stop'
$repo = Resolve-Path (Join-Path $PSScriptRoot '..\..')
$dist = if ($env:DIST_DIR) { $env:DIST_DIR } else { Join-Path $repo 'dist' }
New-Item -ItemType Directory -Force -Path $dist | Out-Null
Push-Location $repo
try {
    $version = (Select-String -Path Cargo.toml -Pattern '^version\s*=\s*"([^"]+)"' |
        Select-Object -First 1).Matches[0].Groups[1].Value
    $msi = Join-Path $dist "Skie-$version-x86_64.msi"
    cargo wix --package skie-app --nocapture --output $msi
    if ($LASTEXITCODE -ne 0) { throw 'cargo wix failed' }

    if ($env:WINDOWS_CERTIFICATE_PFX_BASE64) {
        $pfx = Join-Path $env:RUNNER_TEMP 'skie-cert.pfx'
        [IO.File]::WriteAllBytes($pfx, [Convert]::FromBase64String($env:WINDOWS_CERTIFICATE_PFX_BASE64))
        signtool sign /f $pfx /p $env:WINDOWS_CERTIFICATE_PASSWORD /fd SHA256 `
            /tr http://timestamp.digicert.com /td SHA256 $msi
        Remove-Item $pfx
    } else {
        Write-Host 'No signing certificate configured: the MSI is unsigned.'
    }
    Write-Host "built $msi"
} finally {
    Pop-Location
}
