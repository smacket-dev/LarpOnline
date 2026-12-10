# Install and play Larp Online

## Install the mod

1. Get the **Windows x64 playtest ZIP** from [Releases](https://github.com/smacket-dev/LarpOnline/releases). Every player needs the same protocol release and a working [Larp](https://github.com/larpcity/larp) installation using the supported Xbox Series master build, hash prefix `b99f876b74d4a77f`.
2. Close Larp. Open your Larp installation folder, the one that contains `bin` and `mods`. Copy `larp_online.dll` from the ZIP into `mods`. Create that folder if needed.
3. Start Larp once to create `mods\larp_online.ini`. You can also copy `larp_online.example.ini` from the ZIP to that path before the first launch. Set `name` to the name other players should see.
4. Load a story save and get into free roam. Players can only see one another when their characters are close enough to load into the same area, so pick a meeting spot before joining.

## Join a friend

Ask the host for the **address, UDP port, and certificate fingerprint** printed by the server. Open `Larp\mods\larp_online.ini`, replace the example address and placeholder fingerprint, and save.

```ini
name = Guest
mode = story
server = 192.168.1.50:7788
fingerprint = PASTE_THE_HOSTS_64_HEX_DIGIT_FINGERPRINT
```

Add `password =` followed by the host's password if the server uses one. Use **F2** in free roam to connect using this file. If the host sends a `larp://` invite instead, use `/join` followed by the complete invite in the command bar or with the PowerShell helper below.

Wait for the connected notice. If the connection fails, check the address, port and fingerprint with the host. Restarting the game is unnecessary after editing the address or fingerprint. Return to story first, save the changes, and press **F2** to join again.

## Browse public servers

Press **F4** on a Larp build with overlay input capture, or use the PowerShell helper below. Run `/servers`, choose the number shown beside a server, then run `/join NUMBER`. For a longer list, use `/servers PAGE` to select a different page and use a number from that page. The directory pins the certificate for the chosen server. An empty list means the directory has no eligible entries at that refresh. Private sessions still work by address or invite.

To browse a custom directory, set `servers` in `larp_online.ini` to its HTTPS URL or a local JSON path. Relative paths start beside the DLL. Remove the setting to use the default feed again.

## Controls and world commands

| Input | Action |
|---|---|
| **F2** | Join the configured server or return to story |
| **F1** | Show or hide the Online HUD |
| **F3** | Open chat. Type a message and press **Enter**. |
| **F4** | Open commands. Press **Escape** to dismiss the bar. |
| `/story` | Leave and return to your recorded story position |
| `/join INVITE` | Join a specific server |
| `/clock 17 45` | Set 24-hour in-game time |
| `/weather rain` | Set weather using a supported name, such as `rain` or `clear` |
| `/help` | Show the command shortcuts |

Typing in the overlay requires a Larp build with overlay input capture. Keyboard, mouse, and controller input are held from the game until you close chat and release any held controls.

Use the game's normal vehicle controls to approach, enter, and leave vehicles. Shared seats and driver handoff are still being tested. The in-game overlay shows connection status, other players, chat, and world settings. Public servers disable PvP.

## Send commands from PowerShell

If F3 or F4 reports that Larp needs overlay input capture, leave the game running and open PowerShell in the extracted playtest ZIP folder. Set `$mods` to the directory containing your installed DLL. The Online HUD and `larp_online.log` show the replies. Run one command at a time and wait for its reply before sending the next one.

```powershell
$mods = 'C:\Games\Larp\mods'
.\tools\send-larp-online-command.ps1 -ModDirectory $mods -Command 'servers'
.\tools\send-larp-online-command.ps1 -ModDirectory $mods -Command 'join 1'
.\tools\send-larp-online-command.ps1 -ModDirectory $mods -Command 'chat Meet at the pier'
```

Use the same helper for `online`, `story`, `join INVITE`, `servers PAGE`, `clock 17 45`, and `weather rain`. It queues the command beside the DLL using `larp_online.cmd`. For an isolated test profile, use the mod directory printed by the isolated launcher.

## Story saves and optional regions

Save your story game before going online. The mod blocks story-save writes during an online session. To leave, use **F2** or `/story` and allow the character to return to the story position before saving. Keep a separate test profile if you are testing a new build. The Windows ZIP includes the isolated launcher described in [the playtest guide](../PLAYTEST.md).

Hosts and players can load a local secret-region TSV using `secrets = path/to/regions.tsv`. Use the same bounds for the supported game build on each PC. The first row should contain the following tab-separated column names.

```text
asset_key32    asset    load_mode    min_x    min_y    min_z    max_x    max_y    max_z
```

Use a nonzero hexadecimal zone ID, a display asset name, `PlayerInBounds` as the mode, and finite minimum and maximum coordinates. This feature reports entry into configured regions. In-game secret completion remains a separate milestone.

## Troubleshoot a connection

- **The DLL never loads.** Confirm the DLL is inside `mods`, that Larp was restarted after copying it, and that the game uses the supported build. `mods\larp_online.log` records the title build and hook status.
- **The server times out.** Ask the host for the correct player-facing port, then use the probe in the [hosting guide](HOSTING.md). A TCP port check does not test this UDP connection.
- **The fingerprint changed.** Get the current fingerprint directly from the host. A host that lost its server identity files creates a new certificate. Update your config after confirming the change.
- **The server rejects the version or password.** Match the mod and server releases. Verify the password or ask the host to whitelist your exact player name.
- **You can connect but see nobody.** Meet in the same part of the map, in free roam and within about 120 meters on first approach. Check the names and positions in `larp_online.log`.
