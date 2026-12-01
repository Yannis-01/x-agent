# Dot-source from a PowerShell session: . ./scripts/enter-dev-env.ps1
$codeAgentRoot = Split-Path -Parent $PSScriptRoot
$codeAgentCargoBin = Join-Path $env:USERPROFILE '.cargo/bin'
if (-not (Test-Path -LiteralPath (Join-Path $codeAgentCargoBin 'cargo.exe'))) {
    throw 'Rust is missing. Install rustup from https://rust-lang.org/tools/install/ first.'
}
$env:PATH = $codeAgentCargoBin + [IO.Path]::PathSeparator + $env:PATH
$env:CARGO_HOME = Join-Path $codeAgentRoot '.tools/cargo'
$env:RUSTUP_HOME = Join-Path $env:USERPROFILE '.rustup'
$env:PYTHONIOENCODING = 'utf-8'
$codeAgentProtoc = Join-Path $codeAgentRoot '.tools/protoc-36.2/bin/protoc.exe'
if (-not $env:PROTOC -and (Test-Path -LiteralPath $codeAgentProtoc)) {
    $env:PROTOC = $codeAgentProtoc
}
