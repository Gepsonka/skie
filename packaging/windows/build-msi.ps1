# Builds dist\Skie-<version>-x86_64.msi with cargo-wix and optionally signs it.
#
#   cargo install cargo-wix --locked      # also needs the WiX 3 toolset on PATH
#   .\packaging\windows\build-msi.ps1
#
# Optional signing (skipped when unset):
#   $env:WINDOWS_CERTIFICATE_PFX_BASE64 / $env:WINDOWS_CERTIFICATE_PASSWORD   Authenticode cert
#
# Skie talks to Podman on Windows over its named pipe (skie-podman/src/transport.rs). The release
# executable is a GUI-subsystem program with the icon from packaging/assets embedded by
# crates/skie-app/build.rs. The release workflow installs the WiX 3 toolset before running this.
$ErrorActionPreference = 'Stop'
$repo = Resolve-Path (Join-Path $PSScriptRoot '..\..')
$dist = if ($env:DIST_DIR) { $env:DIST_DIR } else { Join-Path $repo 'dist' }
New-Item -ItemType Directory -Force -Path $dist | Out-Null
Push-Location $repo
try {
    $version = (Select-String -Path Cargo.toml -Pattern '^version\s*=\s*"([^"]+)"' |
        Select-Object -First 1).Matches[0].Groups[1].Value
    $msi = Join-Path $dist "Skie-$version-x86_64.msi"
    # cargo reports progress on stderr. Windows PowerShell 5.1 turns native stderr into a terminating
    # error under 'Stop', so judge the command by its exit code instead.
    $ErrorActionPreference = 'Continue'
    cargo wix --package skie-app --nocapture --output $msi
    $wixExit = $LASTEXITCODE
    $ErrorActionPreference = 'Stop'
    if ($wixExit -ne 0) { throw 'cargo wix failed' }

    if ($env:WINDOWS_CERTIFICATE_PFX_BASE64) {
        $pfx = Join-Path $env:RUNNER_TEMP 'skie-cert.pfx'
        [IO.File]::WriteAllBytes($pfx, [Convert]::FromBase64String($env:WINDOWS_CERTIFICATE_PFX_BASE64))
        # signtool ships with the Windows SDK but is not on PATH on the hosted runners.
        $signtool = (Get-Command signtool.exe -ErrorAction SilentlyContinue).Source
        if (-not $signtool) {
            $signtool = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\*\x64\signtool.exe" |
                Sort-Object FullName | Select-Object -Last 1 -ExpandProperty FullName
        }
        if (-not $signtool) { throw 'signtool.exe not found (install the Windows SDK)' }
        & $signtool sign /f $pfx /p $env:WINDOWS_CERTIFICATE_PASSWORD /fd SHA256 `
            /tr http://timestamp.digicert.com /td SHA256 $msi
        if ($LASTEXITCODE -ne 0) { throw 'signtool failed' }
        Remove-Item $pfx
    } else {
        Write-Host 'No signing certificate configured: the MSI is unsigned.'
    }
    Write-Host "built $msi"
} finally {
    Pop-Location
}
