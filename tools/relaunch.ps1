# Restarts the game for a larp-online test: closes it (its window, as the X button does), puts in a
# staged mods\larp_online.dll.next if there is one, and starts it again through Steam (for the
# controller). Steam sometimes shows the game running while the launcher never starts it: the
# launcher ("Larp - Series X.exe") then sits with no PowerShell under it. That launcher is stopped
# and Steam asked again, up to three times.
param(
    [string]$Larp = 'C:\Games\GTA VI\larp\Larp',
    [string]$SteamUrl = 'steam://rungameid/17774888773490835456'
)
$ErrorActionPreference = 'Stop'

function Wait-Until([scriptblock]$Test, [int]$Seconds) {
    $until = (Get-Date).AddSeconds($Seconds)
    while ((Get-Date) -lt $until) {
        if (& $Test) { return $true }
        Start-Sleep -Milliseconds 500
    }
    return $false
}

# 1. Close the game.
$game = Get-Process -Name larp -ErrorAction SilentlyContinue
if ($game) {
    $game | ForEach-Object { $null = $_.CloseMainWindow() }
    if (-not (Wait-Until { -not (Get-Process -Name larp -ErrorAction SilentlyContinue) } 30)) {
        Write-Host 'the game did not close in 30 s: stopping it'
        Stop-Process -Name larp -Force
    }
    $null = Wait-Until { -not (Get-Process -Name 'Larp - Series X' -ErrorAction SilentlyContinue) } 10
    Write-Host 'game closed'
}
Get-Process -Name 'Larp - Series X' -ErrorAction SilentlyContinue | Stop-Process -Force

# 2. A staged mod build.
$mods = Join-Path $Larp 'mods'
$next = Join-Path $mods 'larp_online.dll.next'
if (Test-Path $next) {
    Move-Item -Force $next (Join-Path $mods 'larp_online.dll')
    Write-Host 'installed the staged larp_online.dll'
}

# 3. Start it through Steam; retry a launcher that stalls.
for ($try = 1; $try -le 3; $try++) {
    Start-Process $SteamUrl
    $started = Wait-Until {
        $w = Get-CimInstance Win32_Process -Filter "Name='Larp - Series X.exe'"
        $w -and (Get-CimInstance Win32_Process -Filter "ParentProcessId=$($w.ProcessId)")
    } 20
    if ($started -and (Wait-Until { Get-Process -Name larp -ErrorAction SilentlyContinue } 30)) {
        Write-Host "game started (try $try)"
        exit 0
    }
    Write-Host "try ${try}: the launcher stalled; stopping it and asking Steam again"
    Get-Process -Name 'Larp - Series X' -ErrorAction SilentlyContinue | Stop-Process -Force
    Start-Sleep 3
}
throw 'the game did not start after three tries'
