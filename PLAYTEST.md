# Larp Online playtest

Use two Windows x64 PCs on the same private network. Each player needs a working Larp install with the Xbox Series master build starting `b99f876b74d4a77f`. Use the protocol 8 server, bot, and DLL from this package together. Pick a free-roam meeting spot and save your story progress before joining.

## Host the relay

Open PowerShell in the extracted folder on the host PC. Replace `192.168.1.50` with the host's LAN IPv4 address and run this command.

```powershell
.\larp-online-server.exe --bind 192.168.1.50:7788 --no-pvp
```

Leave that window open. The relay prints its UDP address and certificate fingerprint. Give both values to the guest. The relay creates its certificate and private key beside the EXE on first run. Keep that key on the host.

## Optional public UDP relay

When using `larp-online-relay.exe` separately, set the same `LARP_ONLINE_RELAY_TOKEN` environment variable on the relay and the host server. Use a randomly generated secret of 32–128 bytes and transfer it only over a trusted private channel. The relay challenges the host and verifies an HMAC before accepting registration; it does not receive the token itself. Do not put the token in command-line arguments, logs, screenshots, or a public server list. Both programs refuse relay use if the token is missing or outside the supported length.

## Check the connection from the guest PC

From PowerShell in the extracted folder, replace the example address and paste the relay's fingerprint inside the quotes.

```powershell
.\larp-online-bot.exe 192.168.1.50:7788 --probe --pin 'PASTE_THE_FINGERPRINT'
```

The check waits up to five seconds for the relay to welcome it. It verifies the fingerprint and exits without sending a position. If it times out, check the host address and UDP port. If the fingerprint is rejected, compare it with the value in the host's relay window.

## Join from each PC

1. Close Larp, copy `larp_online.dll` into `Larp\mods`, and start Larp again. The mod creates `larp_online.ini` in that folder if needed.
2. Load into story free roam near the agreed meeting spot. Set `server` to the host's LAN address with port `7788` and `fingerprint` to the value the relay printed. Give each player a different `name`. Keep `mode = story` for startup.
3. Press **F2** to switch between Online and Story. Press **F1** to show or hide the Online HUD, **F3** to open chat, or **F4** to start a slash command such as `/story`. Press **Enter** to send or **Escape** to close chat. Use `/join larp://HOST:PORT?pin=FINGERPRINT` for a different server.

F3 and F4 require Larp's overlay input-capture export. Use the [PowerShell command helper](docs/PLAYING.md#send-commands-from-powershell) on builds without that export.
4. Text chat requires a Larp build with the `LarpSetOverlayInputCapture` export, such as the paired v1.3.0-local build. While chat is open, Larp holds keyboard, mouse, and controller input from the game. Release any held controls after sending or cancelling to resume play.

## Run two clients on one PC

Use separate isolated profiles for saves, shader caches, mod settings, and logs. `tools\launch-isolated.ps1` supports `-AllowParallel` with a distinct `-Profile` per client. The profile stays locked until that game exits. `-LowSettings` starts each client windowed at 1280x720 and 30 FPS, uses FSR performance mode, drops texture detail two levels, disables frame generation, and caps the stream budget at 2000 MB.

For these isolated launches, keep the packaged DLL in the extracted folder. Supply a separate INI for each profile with the same server and fingerprint and a different player name. A DLL already active under `Larp\mods` or `Larp\bin\mods` takes precedence. Close the game and move that DLL out of the active mod folders before using `-OnlineDll`.

```powershell
.\tools\launch-isolated.ps1 -LarpRoot 'C:\Games\GTA VI\larp\Larp' -Profile online-a -AllowParallel -LowSettings -OnlineDll .\larp_online.dll -OnlineConfig .\online-a.ini
.\tools\launch-isolated.ps1 -LarpRoot 'C:\Games\GTA VI\larp\Larp' -Profile online-b -AllowParallel -LowSettings -OnlineDll .\larp_online.dll -OnlineConfig .\online-b.ini
```

Find each client's `larp_online.ini`, `larp_online.log`, and command file in `target\playtest-profiles\PROFILE\local-app-data\larp\mods` under the extracted folder. Omit `-OnlineConfig` to retain the profile's settings or let the DLL generate its first-run INI there.

The one-PC protocol 8 test used `-Console series-s -CardBudgetMB 4096` for the guest. Both clients exchanged chat and free-roam positions and spawned each other's characters when they came within range. The guest applied the host's clock and weather, then left and restored its story position. It was closed when system commit headroom reached roughly 1.6 GiB. Use two PCs for longer checks.

## Protocol 8 local client and bot test

On December 10, the isolated Series X client joined a pinned local server, exchanged chat with a bot, and sent free-roam movement. It blocked a story-save write while online and restored the saved story position on leave. After rejoin, a nearby bot spawned an owned character, paused movement snapshots for six seconds, and spawned a replacement when snapshots resumed. The game applied 17:45 and rain, and the bot received the world updates. That build predates the new server-side combat checks. Live combat, secret discovery, shared vehicle handoff, gait, and overlay layout still need acceptance.

## Earlier protocol 7 tests

The earlier test used a localhost relay on `127.0.0.1:7788` with PvP disabled. Client A, profile `m3-a`, loaded the mod and joined as `TestA`. Its log recorded the protocol-7 `TestBot` as player 5 and received repeated position updates. F9 logged `visible=true`. The character and overlay layout still needed an on-screen check.

For the earlier protocol-7 client test, the release DLL was rebuilt and copied to `Larp\mods\larp_online.dll`; source and installed hashes matched. Computer Use blocked relaunching the game, so that build was not exercised in-game. The protocol-8 build's install and test status is recorded below.

Client B was stopped after system commit reached about 59.56/60.45 GiB with only 525 MiB available. After it exited, headroom recovered; before the latest single-client restart, 11.2 GiB was available and commit was 41.5/59.4 GiB. Do not retry two full clients on this PC without reassessing memory; use two PCs for the human-to-human checks. The protocol-7 bot was stopped after the bounded test. That live test predates the protocol-8 secret-discovery event; deploy matching protocol-8 server and mod builds before resuming.

The low stream budget can cause visible texture pop-in. Low graphics settings do not halve the game's committed memory.

For a command-file join, open PowerShell in `Larp\mods` and run this command.

```powershell
Set-Content -LiteralPath .\larp_online.cmd -Encoding ascii -Value online
```

Check `larp_online.log` next to the DLL for `mode: online` and `online: connected` before testing movement. If only the host can connect, check that both PCs can reach the host's LAN address over UDP port `7788`.

Run this command when you want to leave. To correct the address or fingerprint, switch to story, save the edit, and join again.

```powershell
Set-Content -LiteralPath .\larp_online.cmd -Encoding ascii -Value story
```

## What to check

- Meet at the same spot. Take turns walking, stopping, sprinting, and turning. Compare what each of you sees.
- Have one player move more than 140 m away, then come back within 120 m. Check that their character disappears and returns.
- Have the guest return to story and rejoin. Check that the host sees the departure and return. At the end, both players should return to their original story positions.
- Have one player drive. Check that the other player can see the vehicle, get into a passenger seat, and get out. Swap drivers and repeat before returning to story.
- While online, send chat and try `/clock 17 45` and `/weather rain`. Compare the overlay and game world on both PCs.
- To test W5, set `secrets` in `larp_online.ini` to a user-provided TSV with the `asset_key32`, `asset`, `load_mode`, and `min_x/min_y/min_z/max_x/max_y/max_z` columns. The mod considers only `PlayerInBounds` rows, reports first entry once per local process, and relays the zone ID to peers. Use the same game-version TSV on both PCs. This reports entry into the configured bounds; it does not yet prove the game's secret-completion state.

To test chat from the command file, run this in `Larp\mods`. Both logs should show the server's copy of the message.

```powershell
Set-Content -LiteralPath .\larp_online.cmd -Encoding ascii -Value 'chat I am by the shop'
```

Keep `larp_online.log` from both PCs and note what each player saw. The mod starts a fresh log on its next launch.

## Browse a configured server list

Use `/servers` and then `/join NUMBER` to join from the public directory. Use `/servers 2` to see the next page. The connection pins the fingerprint in the selected entry. Set `servers` in `larp_online.ini` to a local JSON file or custom HTTPS feed to use a different directory. Forks can override the default HTTPS feed with `LARP_ONLINE_DIRECTORY_URL` at build time. Private joins by address or invite work without the directory.

Each entry needs a `name`, a relay or tunnel `address` in `hostname:port` form, and a 64-digit `fingerprint`. Optional fields are `region`, `max_players`, and `rules`. Private LAN sessions can use the direct address and fingerprint above without setting `servers`.

## Submit a public server

Start the server with `--public`, `--no-pvp`, and a relay or tunnel. The directory accepts open servers with any capacity from one to eight. Run a public server under a dedicated unprivileged account. Use the relay's public player endpoint and the server's printed certificate fingerprint for the entry. For `--relay`, the tunnel port you pass to the host and the relay's public player port can differ.

Before submitting an entry, check its relay hostname from the host PC against every public IP the host uses. Enter each address privately where you run the checker. The registry and the PR need only the public relay endpoint.

```powershell
.\larp-online-list-check.exe HOST_PUBLIC_IP .\my-entry.json
```

Submit the entry to `server-directory/registry.json` in the directory repository by pull request. Maintainers verify relay ownership and add trusted endpoints to `server-directory/relays.txt`. Use `larp-online-list-check --validate-registry registry.json relays.txt` for the same offline validation as the pull request workflow.

The refresh workflow runs twice per hour, after registry changes, or by manual dispatch from the default branch. It connects through each approved relay with the listed certificate pinned and checks that the server opted into public listing, speaks the directory's protocol, and matches the declared capacity. It writes the passing entries to `servers.json` on the dedicated `server-list` branch. An offline entry can return to the feed on a subsequent refresh when its approved server is back. The public feed URL uses the form `https://raw.githubusercontent.com/OWNER/REPO/server-list/servers.json`.

The initial registry is empty. It begins listing servers after the first externally reachable relay is approved and passes the refresh checks.

## Build from the included source

From the extracted folder, run `cargo build --workspace --release --locked` with the included Rust toolchain on Windows x64. Cargo writes the binaries to `target\release`.
