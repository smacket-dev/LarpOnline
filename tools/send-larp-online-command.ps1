param(
    [Parameter(Mandatory)] [string]$ModDirectory,
    [Parameter(Mandatory)] [string]$Command
)

$ErrorActionPreference = 'Stop'
$mods = (Resolve-Path -LiteralPath $ModDirectory).Path
if (-not (Test-Path -LiteralPath (Join-Path $mods 'larp_online.dll') -PathType Leaf)) {
    throw 'Select the directory containing the loaded larp_online.dll.'
}

$line = $Command.Trim()
if ($line.StartsWith('/')) {
    $line = $line.Substring(1).TrimStart()
}
if (-not $line -or $line -match '[\x00-\x1f\x7f]') {
    throw 'Enter one command on a single line.'
}

$destination = Join-Path $mods 'larp_online.cmd'
$pending = Join-Path $mods ('.larp-online-command-' + [Guid]::NewGuid().ToString('N') + '.tmp')
try {
    [IO.File]::WriteAllText($pending, $line, [Text.UTF8Encoding]::new($false))
    try {
        [IO.File]::Move($pending, $destination)
    } catch [IO.IOException] {
        if (Test-Path -LiteralPath $destination) {
            throw 'A Larp Online command is already queued. Wait for the running mod to consume it.'
        }
        throw
    }
} finally {
    if (Test-Path -LiteralPath $pending) {
        Remove-Item -LiteralPath $pending
    }
}
