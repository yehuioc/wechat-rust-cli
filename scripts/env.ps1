# Public build uses a standard Rust MSVC toolchain and a developer shell.
$projectRoot = Split-Path -Parent $PSScriptRoot
$env:CARGO_BUILD_TARGET = 'x86_64-pc-windows-msvc'
$env:CARGO_TARGET_DIR = Join-Path $projectRoot 'target'
$env:WECHAT_CARGO = (Get-Command cargo.exe -ErrorAction Stop).Source
$env:TEMP = Join-Path $projectRoot '.tmp/build/temp'
$env:TMP = $env:TEMP
[void][IO.Directory]::CreateDirectory($env:TEMP)
