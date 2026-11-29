<#
Runs every linter CI runs (ci.yml and lint.yml). Tools that are not installed are skipped with a
note, so the script works on a fresh machine; CI installs all of them.

    .\scripts\lint.ps1          check everything
    .\scripts\lint.ps1 -Fix     also apply formatters (cargo fmt, taplo, ruff format)
#>
param([switch]$Fix)
$ErrorActionPreference = 'Continue'
Set-Location (Join-Path $PSScriptRoot '..')
$failed = @()

function Invoke-Step([string]$Name, [scriptblock]$Command, [string]$Tool = '') {
    if ($Tool -and -not (Get-Command $Tool -ErrorAction SilentlyContinue)) {
        Write-Output "==> ${Name}: skipped ($Tool is not installed)"
        return
    }
    Write-Output "==> $Name"
    & $Command
    if ($LASTEXITCODE -ne 0) { $script:failed += $Name }
}

if ($Fix) {
    cargo fmt --all
    if (Get-Command taplo -ErrorAction SilentlyContinue) { taplo fmt }
    if (Get-Command ruff -ErrorAction SilentlyContinue) { ruff format }
}

Invoke-Step 'rustfmt' { cargo fmt --all --check }
Invoke-Step 'clippy' { cargo clippy --workspace --all-targets --locked -- -D warnings }
$env:RUSTDOCFLAGS = '-D warnings'
Invoke-Step 'rustdoc' { cargo doc --workspace --no-deps --document-private-items --locked }
Remove-Item Env:\RUSTDOCFLAGS
Invoke-Step 'cargo-deny' { cargo deny check --hide-inclusion-graph } 'cargo-deny'
Invoke-Step 'cargo-machete' { cargo machete --with-metadata } 'cargo-machete'
Invoke-Step 'typos' { typos } 'typos'
Invoke-Step 'taplo fmt' { taplo fmt --check } 'taplo'
Invoke-Step 'taplo lint' { taplo lint } 'taplo'
Invoke-Step 'actionlint' { actionlint } 'actionlint'
Invoke-Step 'ruff check' { ruff check } 'ruff'
Invoke-Step 'ruff format' { ruff format --check } 'ruff'
if (Get-Module -ListAvailable PSScriptAnalyzer) {
    Write-Output '==> PSScriptAnalyzer'
    Invoke-ScriptAnalyzer -Path packaging -Recurse -Settings PSScriptAnalyzerSettings.psd1 -EnableExit
    if ($LASTEXITCODE -ne 0) { $failed += 'PSScriptAnalyzer' }
} else {
    Write-Output '==> PSScriptAnalyzer: skipped (module is not installed)'
}

if ($failed.Count) {
    Write-Output ''
    Write-Output ('FAILED: ' + ($failed -join ', '))
    exit 1
}
Write-Output ''
Write-Output 'all lints passed'
