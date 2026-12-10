param(
    [Parameter(Mandatory)] [string]$LarpRoot,
    [ValidatePattern('^[a-zA-Z0-9_-]+$')] [string]$Profile = 'm3',
    [string]$OnlineDll,
    [string]$OnlineConfig,
    [string]$InputScript,
    [ValidateSet('series-x', 'series-s')] [string]$Console = 'series-x',
    [ValidateRange(1, 65536)] [int]$CardBudgetMB,
    [switch]$Check,
    [switch]$AllowParallel,
    [switch]$LowSettings
)

$ErrorActionPreference = 'Stop'
$root = (Resolve-Path -LiteralPath $LarpRoot).Path
$project = Split-Path -Parent $PSScriptRoot
$data = Join-Path $project "target\playtest-profiles\$Profile"
$bin = Join-Path $root 'bin'
$runner = Join-Path $bin 'larp.exe'
$gameDir = (Get-Content -LiteralPath (Join-Path $root 'game-dir.txt') -TotalCount 1).Trim()
$title = Join-Path $gameDir 'game_scarlett_master.exe'
if (-not (Test-Path -LiteralPath $runner -PathType Leaf) -or -not (Test-Path -LiteralPath $title -PathType Leaf)) {
    throw 'The Larp installation or configured game executable is missing'
}
if ($OnlineConfig -and -not $OnlineDll) {
    throw '-OnlineConfig requires -OnlineDll'
}

$launch = [System.Diagnostics.ProcessStartInfo]::new()
$launch.FileName = $runner
$launch.WorkingDirectory = $root
$launch.UseShellExecute = $false
$launch.CreateNoWindow = $true
$launch.EnvironmentVariables['LARP_GAME_DIR'] = $gameDir
$cache = if ($AllowParallel) { Join-Path (Join-Path $root 'cache') $Profile } else { Join-Path $root 'cache' }
$launch.EnvironmentVariables['LARP_CACHE_DIR'] = $cache
$launch.EnvironmentVariables['LARP_DATA_DIR'] = $data
$launch.EnvironmentVariables['LARP_DLSS_PATH'] = Join-Path $bin 'dlss'
$launch.EnvironmentVariables['LARP_FSR_PATH'] = Join-Path $bin 'fsr'
if ($InputScript) {
    $launch.EnvironmentVariables['LARP_INPUT_SCRIPT'] = (Resolve-Path -LiteralPath $InputScript).Path
}
if ($OnlineDll) {
    $localAppData = Join-Path $data 'local-app-data'
    $isolatedMods = Join-Path $localAppData 'larp\mods'
    foreach ($installationMods in @((Join-Path $root 'mods'), (Join-Path $bin 'mods'))) {
        if (Test-Path -LiteralPath (Join-Path $installationMods 'larp_online.dll')) {
            throw "An installed Larp Online DLL in '$installationMods' would take precedence over the isolated DLL"
        }
    }
    $launch.EnvironmentVariables['LOCALAPPDATA'] = $localAppData
}
if ($LowSettings) {
    $launch.EnvironmentVariables['LARP_RESOLUTION'] = '1280x720'
    $launch.EnvironmentVariables['LARP_FRAME_RATE'] = '30'
    $launch.EnvironmentVariables['LARP_DISPLAY_MODE'] = 'windowed'
    $launch.EnvironmentVariables['LARP_UPSCALER'] = 'fsr'
    $launch.EnvironmentVariables['LARP_UPSCALER_SCALE'] = 'performance'
    $launch.EnvironmentVariables['LARP_FRAME_GENERATION'] = 'off'
    $launch.EnvironmentVariables['LARP_TEXTURE_DETAIL'] = '2 levels down'
}

if ($Check) {
    $launch.Arguments = 'config'
    $launch.RedirectStandardOutput = $true
    $config = [System.Diagnostics.Process]::Start($launch)
    try {
        $output = $config.StandardOutput.ReadToEnd()
        $config.WaitForExit()
        if ($config.ExitCode -ne 0) { throw 'Larp could not resolve its runtime configuration' }
        $output.TrimEnd()
    } finally {
        $config.Dispose()
    }
    return
}

if (-not $AllowParallel -and (Get-Process -Name larp -ErrorAction SilentlyContinue)) {
    throw 'Close the running Larp session before using the isolated profile'
}

$profilePath = Join-Path $data '7952987A'
$seeded = Join-Path $profilePath '.seeded'
$profileLock = $null
if ($AllowParallel) {
    $null = New-Item -ItemType Directory -Force -Path $profilePath
    try {
        $profileLock = [System.IO.File]::Open(
            (Join-Path $profilePath '.running.lock'),
            [System.IO.FileMode]::OpenOrCreate,
            [System.IO.FileAccess]::ReadWrite,
            [System.IO.FileShare]::None
        )
    } catch [System.IO.IOException] {
        throw "The isolated profile '$Profile' is already running"
    }
}
try {
    if (-not (Test-Path -LiteralPath $seeded)) {
        $null = New-Item -ItemType Directory -Force -Path $profilePath
        $story = Join-Path $root 'data\7952987A'
        foreach ($name in 'saves','storage','settings.ini') {
            $from = Join-Path $story $name
            if (Test-Path -LiteralPath $from) {
                Copy-Item -LiteralPath $from -Destination $profilePath -Recurse -Force
            }
        }
        Set-Content -LiteralPath $seeded -Encoding ascii -Value 'Isolated Larp playtest profile'
    }
    if ($OnlineDll) {
        $null = New-Item -ItemType Directory -Force -Path $isolatedMods
        Copy-Item -LiteralPath $OnlineDll -Destination (Join-Path $isolatedMods 'larp_online.dll') -Force
        if ($OnlineConfig) {
            Copy-Item -LiteralPath $OnlineConfig -Destination (Join-Path $isolatedMods 'larp_online.ini') -Force
        }
        "Larp Online settings and log at $isolatedMods"
    }

    $arguments = @('run', "`"$title`"", '--execute', '--console', $Console)
    if ($LowSettings) { $arguments += @('--stream-budget', '2000') }
    if ($CardBudgetMB) { $arguments += @('--card-budget', $CardBudgetMB) }
    $arguments += @('--', '-skipToIIS')
    $launch.Arguments = $arguments -join ' '
    $game = [System.Diagnostics.Process]::Start($launch)
    try {
        "Larp PID $($game.Id), test data at $data, cache at $cache"
        if ($AllowParallel) {
            $game.WaitForExit()
            "Larp exited with code $($game.ExitCode)"
        }
    } finally {
        $game.Dispose()
    }
} finally {
    if ($profileLock) { $profileLock.Dispose() }
}
