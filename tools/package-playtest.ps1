param([string]$BuildDirectory)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$target = Join-Path $root 'target'
if ($BuildDirectory) {
    $build = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($BuildDirectory)
} else {
    $build = $target
}
$windowsTarget = 'x86_64-pc-windows-msvc'

Push-Location -LiteralPath $root
try {
    cargo build --locked --release --target $windowsTarget --target-dir $build `
        -p larp-online -p larp-online-net -p larp-online-server
    if ($LASTEXITCODE -ne 0) { throw 'The playtest build failed' }

    $release = Join-Path (Join-Path $build $windowsTarget) 'release'
    $files = @(
        (Join-Path $release 'larp_online.dll')
        (Join-Path $release 'larp-online-server.exe')
        (Join-Path $release 'larp-online-relay.exe')
        (Join-Path $release 'larp-online-list-check.exe')
        (Join-Path $release 'larp-online-bot.exe')
        (Join-Path $root 'README.md')
        (Join-Path $root 'PLAYTEST.md')
        (Join-Path $root 'larp_online.example.ini')
        (Join-Path $root 'LICENSE')
        (Join-Path $root 'Cargo.toml')
        (Join-Path $root 'Cargo.lock')
        (Join-Path $root 'rust-toolchain.toml')
        (Join-Path $root 'crates')
        (Join-Path $root 'docs')
        (Join-Path $root 'hosting')
        (Join-Path $root 'tools')
        (Join-Path $root 'server-directory')
    )
    $archive = Join-Path $target 'larp-online-playtest-windows-x64.zip'
    $pending = Join-Path $target ('.playtest-' + [guid]::NewGuid() + '.zip')
    Compress-Archive -LiteralPath $files -DestinationPath $pending
    Move-Item -LiteralPath $pending -Destination $archive -Force
    Get-Item -LiteralPath $archive | Select-Object FullName,Length
} finally {
    Pop-Location
}
