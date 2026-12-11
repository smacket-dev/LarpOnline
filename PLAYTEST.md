# Larp Online playtest

Use two Windows x64 PCs on the same private network. Each player needs a working Larp install with the Xbox Series master build starting `b99f876b74d4a77f`. Use the server, bot, and DLL from the same package. Pick a free-roam meeting spot and save your story progress before joining.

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

## Verify native prologue phase reporting

Use the matching protocol 18 client and server from the development package. Start a private server and use separate test profiles for host and guest. Leave `profile_key` empty for this test so a previous free-roam checkpoint cannot affect the starting location.

1. Configure both clients with the server address and fingerprint. Set `mode = online` so they can connect before entering Story. Start the host first and wait for `online: connected as player` in its log, then start the guest.
2. Select **New Game** on the host and reach the first playable section of the built-in prologue. In both logs, check for `program=0xb5ddd565`, the same host `instance` and `phase`, and `aligned guests=[]` while the guest is outside that phase.
3. Start **New Game** in the guest window and reach the host's phase by playing the original objectives. The `aligned guests` list should add the guest's player number. Repeat at the next phase and verify that the roster clears until the guest reaches it.
4. Close the guest while aligned. The host should log an empty roster. In a separate run, close the host while aligned and check that the guest receives a new host assignment with no active mission. Save both logs.

This check covers phase reporting in independently running games. Playable shared roles and automatic checkpoint progression require their own in-game tests.

## Verify remote character models

Use matching client and server builds. Join from two games with different character models and meet in the same streamed area. The remote character may first appear with the local model while its own asset loads. Check that it changes to the other player's model without requiring a rejoin. Move out of range, return, and then disconnect. Confirm that the remote character disappears when out of range or disconnected and returns when snapshots resume.

For a streaming check, use a registered model absent from the observing game at the start. Check `larp_online.log` for a queued request, a loaded asset, a character upgrade, and release of the request. Repeat after the peer changes their model during the same connection. Verify that the existing character stays visible while the replacement loads and that leaving removes the character.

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
- During the swap, have the driver vacate the seat while the passenger stays in the car. Confirm the car stays present and stops following the former driver's updates. When the second player takes the wheel, check that both games still use the same car and that the remaining passenger can ride with the new driver.
- For vehicle streaming, have the driver bring an automobile whose model is absent from the observer's game. Check that the car first appears with the driver's model. In `larp_online.log`, check that the vehicle spawns with the token from its model request and that the request is then released. Drive out of range and return. Check that the car and driver disappear and reappear together and that the observer can board the returned car.
- While online, send chat and try `/clock 17 45` and `/weather rain`. Compare the overlay and game world on both PCs.
- To test W5, set `secrets` in `larp_online.ini` to a user-provided TSV with the `asset_key32`, `asset`, `load_mode`, and `min_x/min_y/min_z/max_x/max_y/max_z` columns. Use the same game-version TSV on both PCs. Enter and leave a `PlayerInBounds` region. The host and peer should each see a region notice, and repeated crossings in the same session should produce no additional peer notice. A retry can finish after leaving the bounds. The test covers region entry. The game's secret-completion state requires a separate test.

To test chat from the command file, run this in `Larp\mods`. Both logs should show the server's copy of the message.

```powershell
Set-Content -LiteralPath .\larp_online.cmd -Encoding ascii -Value 'chat I am by the shop'
```

Keep `larp_online.log` from both PCs and note what each player saw. The mod starts a fresh log on its next launch.

## Browse a configured server list

Use `/servers` and then `/join NUMBER` to join from the public directory. Use `/servers 2` to see the next page. The connection pins the fingerprint in the selected entry. Set `servers` in `larp_online.ini` to a local JSON file or custom HTTPS feed to use a different directory. Forks can override the default HTTPS feed with `LARP_ONLINE_DIRECTORY_URL` at build time. Private joins by address or invite work without the directory.

On a build with the Online pause hint, pause the game and press **O** when the **LARP ONLINE** keyboard hint appears. Check that **Up** and **Down** move the highlight, **Enter** joins the selected server, and **Esc** returns to the pause menu. Use a local list with nine or more entries to check scrolling. Repeat with an empty list and an unavailable source. Confirm that leaving the game window releases input capture and that **O** outside the pause screen does not open Online.

With a controller supported by Larp, pause the game and click the **right stick** when the controller hint appears. The opening press should leave the first row selected. Try the D-pad and left stick. Hold a direction to scroll, use the bottom face button (**A** on Xbox) to select and the right face button (**B** on Xbox) to return to the pause screen. Confirm that **LARP SETTINGS** still works and the Online hint stays hidden on the map and over other overlays.

Each entry needs a `name`, a relay or tunnel `address` in `hostname:port` form, and a 64-digit `fingerprint`. Optional fields are `region`, `max_players`, and `rules`. Private LAN sessions can use the direct address and fingerprint above without setting `servers`.

## Verify a private position checkpoint

Use the matching server and DLL with the [profile setup](docs/PLAYING.md#resume-your-position-on-a-private-server), and run the client with an isolated save profile. Start the server with `--profiles` and keep its data directory between restarts.

1. Load into free roam and note your story position. Join with **F2**, walk to a recognizable nearby spot, then leave with `/story`. Confirm that you return to your original position.
2. Restart the server using the same data directory. Rejoin with the same personal key. Confirm that the character returns to the online spot and the log records `profile: resumed online position`.
3. Leave again and confirm your story position returns. Launch a second profile with the same display name and a different key, and confirm it starts at its own current location.
4. Rejoin with the first key while seated in a local car. Stay seated until you see the notice that your checkpoint was kept. Verify that another player receives your movement. Get out and leave, then rejoin on foot and confirm that the previously saved position still loads.
5. Repeat the seated timeout. Get out at a new spot and enter `/checkpoint here`. Leave and rejoin on foot. Confirm that your character resumes at the new spot.

## Verify a street race

Set up three zones using the [hosting guide](docs/HOSTING.md#create-a-street-race). Join from two game clients and register both drivers with `/race join`. With one car outside the start zone, confirm `/race start` reports that the drivers are unready. Move both cars into the zone, start the countdown, and have one driver leave early. Both players should receive a cancellation notice. Restage and start again. Wait for **Go!** and confirm the first checkpoint appears for both drivers.

Have one driver visit the finish before the middle checkpoint. Confirm that the HUD still points to the middle checkpoint. Have that driver visit the middle checkpoint and then finish. Have the second driver withdraw with `/race leave`. Confirm `/race results` reports one timed finish and one DNF.

## Verify a server-controlled door

Use matching client and server builds and a known movable door from the [hosting guide](docs/HOSTING.md#move-a-door). Have two players check the local door state. Open it from the server console, including a run where one player approaches the area after the command. Close it and verify both games. Open it again, then return to Story. Check the original local state after the movement settles. Repeat with a player who joins after the console command and a player who disconnects away from the door.

## Verify shared pedestrians and traffic

Start the server with `--shared-population` using matching client and server builds. Join from two games in the same busy area. The first game supplies up to eight nearby pedestrians and six cars. Compare models and movement in the second game. Move outside the area and return, then have the first player leave. Check the log for removal of the first source's pedestrians and cars. Have a third client join to observe the new source.

Observe a car carrying a driver and a passenger. Confirm the second game shows both in the correct seats. If an occupant leaves the car in the source game, check that the second game clears their seat. After leaving the server, check that the replicated cars and occupants are removed.

## Verify an event arena

Configure an arena around a reachable part of free roam. Use the same private server for two clients. Verify that the server accepts an aimed hit when both players are inside and rejects the same hit if one crosses the boundary. Approach a restricted area inside the configured bounds and observe the wanted level. Cross out of the bounds, then re-enter and return to Story. Use the local diagnostic `arena-status` to confirm that the title restores its previous wanted setting on both exit paths.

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
