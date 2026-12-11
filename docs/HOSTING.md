# Host a Larp Online server

## Choose how players will connect

| Who will join | Setup | What to share with players |
|---|---|---|
| Friends on the same network | Direct connection to the host's LAN IP | LAN address, UDP port, and fingerprint |
| Friends who already share a private VPN | Direct connection to the host's VPN IP | VPN address, UDP port, and fingerprint |
| Friends across the internet | UDP relay or your own UDP tunnel | Relay or tunnel player address and fingerprint |
| Players using `/servers` | Public mode behind an approved relay or tunnel | Directory entry with the relay address and pinned fingerprint |

The dedicated server runs without the game. You can run it on your own PC or separately and keep it up while players connect and leave. The standard player port is **7788/UDP**. For the bundled relay, the default player port is **7789/UDP** and the default host tunnel port is **7790/UDP**.

## Start a private session

Download the Windows x64 ZIP or Linux x64 server bundle from [Releases](https://github.com/smacket-dev/LarpOnline/releases). Use the server and client DLL from the same release. Open a terminal in the extracted directory. Create a persistent data directory for the certificate and key.

**Windows PowerShell**

```powershell
New-Item -ItemType Directory -Force .\server-data | Out-Null
.\larp-online-server.exe --bind 0.0.0.0:7788 --dir .\server-data --name "Friends Free Roam" --max-players 8 --no-pvp
```

**Linux x64**

```bash
umask 077
mkdir -p server-data
./larp-online-server --bind 0.0.0.0:7788 --dir ./server-data --name 'Friends Free Roam' --max-players 8 --no-pvp
```

Leave the process running. When the host and guest are on the same PC, use `127.0.0.1:7788`. For another PC on the LAN, use the host's IPv4 address and port, such as `192.168.1.50:7788`. On Windows, use `ipconfig` to find the IPv4 address of the connected adapter. On Linux, use `ip -br address`. Hosts on a private VPN should share their VPN IP and can bind directly to that interface.

If a firewall prevents LAN guests from reaching the server, allow inbound UDP 7788 for `larp-online-server` on the trusted network. On Windows, the following is an optional rule for the Private profile and local subnet. Run it from an elevated PowerShell in the extracted folder.

```powershell
$serverExe = (Resolve-Path .\larp-online-server.exe).Path
New-NetFirewallRule -DisplayName 'Larp Online LAN' -Direction Inbound -Action Allow `
  -Protocol UDP -LocalPort 7788 -Program $serverExe -Profile Private -RemoteAddress LocalSubnet
```

Send each player the address and the server's **64-digit certificate fingerprint**. The host can play too by joining with the [player setup](PLAYING.md). Back up `server-data` privately so restarts or moves retain the same fingerprint. Keep the server key with the host.

### Test from the guest's network

Run the matching bot executable from the extracted package. Replace the address and `FINGERPRINT` in the example. On Linux, use `./larp-online-bot` in place of `.\larp-online-bot.exe`.

```powershell
.\larp-online-bot.exe 192.168.1.50:7788 --probe --pin FINGERPRINT
.\larp-online-bot.exe 192.168.1.50:7788 --status
```

`--probe` tests the pinned QUIC connection and join. `--status` reads the public UDP status reply. A full, passworded, or whitelisted server may answer status and refuse the join. For a passworded server, add `--password` to the probe. For a whitelist, supply `--name` with an allowed player name. A fingerprint failure means the connection reached a different identity. A timeout usually indicates a routing, bind address, or UDP firewall problem.

## Run a relay for remote friends

You need a relay machine with a public hostname and reachable UDP ports. You can run the relay on a small Linux or Windows host. The game server can stay on another network and connect outward to it.

1. Create a random shared relay token of 32–128 bytes. For example, on a machine with OpenSSL, `openssl rand -hex 32` produces a 64-character value. Set `LARP_ONLINE_RELAY_TOKEN` to that same value in both the relay process and the host server process. Transfer it privately. Players only need the public address and certificate fingerprint.
2. On the relay machine, allow inbound UDP **7789** for players and UDP **7790** for the host tunnel. Start the relay. The examples below use Bash. In PowerShell, use `.\larp-online-relay.exe` and `.\larp-online-server.exe`, and set the environment variable for the terminal with `$env:LARP_ONLINE_RELAY_TOKEN = Read-Host 'Shared relay token'`.

   ```bash
   read -rsp 'Shared relay token: ' LARP_ONLINE_RELAY_TOKEN
   printf '\n'
   export LARP_ONLINE_RELAY_TOKEN
   ./larp-online-relay --public 0.0.0.0:7789 --tunnel 0.0.0.0:7790
   ```

3. On the game server machine, set the same environment variable and start the host. Replace `relay.example.com` with the relay hostname. Run this in the same directory as the server binary and your existing `server-data` folder.

   ```bash
   ./larp-online-server --bind 127.0.0.1:7788 --dir ./server-data --relay relay.example.com:7790 --name 'Friends Free Roam' --no-pvp
   ```

4. Tell players to join **`relay.example.com:7789`**, using the fingerprint printed by `larp-online-server`. Check that the host printed a successful tunnel connection before asking players to join. If registration fails, compare the token privately on both machines and check that the host can reach UDP 7790.

If you already have an external UDP tunnel, configure it to forward to the game server's local UDP bind address. Pass `--tunnel-address` with the tunnel's public player-facing hostname and port to print a pinned invite.

## Operate the server

| Option or command | What it does |
|---|---|
| `--max-players 4` | Changes capacity. The supported range is 1–8. |
| `--password YOUR_PASSWORD` | Requires a password in a private session. Players can add it to their INI. |
| `--whitelist Alice,Bob` | Accepts only those player names. Combine it with a password to restrict access further. |
| `--no-pvp` | Disables player damage. Include this for the public directory. |
| `--profiles` | Enables private online position checkpoints in the `profiles` subfolder of the server data directory. |
| `--race-course FILE` | Loads a street race course from a text file at startup. |
| `--mission FILE` | Loads a cooperative mission with ordered rally areas. |
| `--arenas FILE` | Loads event bounds, suppresses wanted-level changes inside them, and limits enabled PvP to players sharing an arena. |
| `--shared-population` | Enables experimental replication of nearby pedestrians and traffic cars from one connected player. |
| `status` and `list` | Show server state or connected players in the foreground console. |
| `kick NAME` | Disconnects a player by name or ID. |
| `ban NAME` and `unban IP` | Manage IP bans for the running server. |
| `whitelist add NAME`, `whitelist remove NAME`, `whitelist list` | Manage the running server's whitelist. Persist it at startup with `--whitelist`. |
| `say MESSAGE` | Sends a server announcement in chat. |
| `door HEX_HASH open` or `door HEX_HASH close` | Requests movement for a registered, movable door. Requires matching client and server builds. |

Use **Ctrl+C** to stop a foreground server. Run `larp-online-server --help` for the supported arguments. On its first launch, the server creates a self-signed certificate and a private key in the `--dir` folder. The Linux bundle includes sample systemd units for unattended startup. Those services run without an interactive console, so configure startup options in the unit and use the status probe for remote checks.

For persistent private co-op, add `--profiles` to your server command and tell players to set a personal `profile_key` in their [client config](PLAYING.md#resume-your-position-on-a-private-server). While checkpoint updates are enabled, the server saves on-foot positions at most once every 15 seconds during play and saves the latest eligible position when a player leaves. A resume timeout protects the previous record until the player successfully resumes or enters `/checkpoint here`. Back up the `profiles` subfolder with the server identity. Use one data directory per running server. Public directory servers and guests use session-only progress.

### Move a door

1. Run the server in a foreground console and have players join with a matching client build.
2. Find the hexadecimal registry hash for the movable door on the supported game build. If you already have a candidate hash, stand near the door and run `tools\send-larp-online-command.ps1 -ModDirectory PATH_TO_MODS -Command "door-status YOUR_HASH"` in a separate PowerShell window. Check the resulting line in `larp_online.log` beside the DLL. It reports whether the door has loaded physics.
3. Type `door YOUR_HASH open` or `door YOUR_HASH close` in the **server** console. Give the door time to move. If a player is away from the door, their client waits until its physics loads.
4. Run `door-status` with the same hash to check the result from nearby. Server console output confirms that the request was queued. Each new connection also receives the latest requested state for each door.

The server tracks up to 16 doors per run and clears the list on restart. Returning to Story requests restoration of the original local target. These commands control movement. Locked doors and mission-controlled interiors need separate handling.

### Share pedestrians and traffic

Add `--shared-population` to the server command and use matching client and server builds. Have the player whose game should supply the shared population join first, then have everyone meet in the same area. The first player's game sends up to eight pedestrians and six cars. Each car can carry the models of its driver and passengers in the first eight seats. If the source player leaves, the server chooses a remaining player as the source.

Each game also runs its local population. Traffic replicas share the car's movement and show its occupants. Taking over a traffic car and sharing reactions to interactions still require integration.

### Set up an arena

1. Choose an area for your race or PvP event. Record coordinates at opposite corners with `/race where`. Include enough vertical room for players and vehicles.
2. Create a UTF-8 file with one arena per line. Put the name before the pipe, then the minimum X, Y, and Z and the maximum X, Y, and Z. This row illustrates the format.

   ```text
   Pier arena | 450 260 -2 490 290 12
   ```

3. Start the server with `--arenas .\arenas.txt` in PowerShell or `--arenas ./arenas.txt` on Linux. Keep your current settings and add `--race-course` if the arena will host a race.
4. Join with a matching client, step into the arena, and check the entry notice. Both players must be inside the same arena for the server to accept a PvP hit. Keep `--no-pvp` for races with combat disabled. Wanted suppression applies inside the arena, and the game restores its previous setting on exit.

### Create a street race

1. Join your server and drive the route you want players to race. Stop at the start, each checkpoint, and the finish. Run `/race where` at each stop and record the vehicle's `x`, `y`, and `z` coordinates. This command also works before you enable a course.
2. Create a UTF-8 text file called `course.txt`. Put the race name on the first line and one `x y z radius` row per stop. Write the start first and finish last. Include 2 to 64 rows, use a radius of 2 to 35 meters, and leave enough space that consecutive zones do not overlap. The coordinates below illustrate the format. Replace them with your own before starting the server.

   ```text
   Pier Sprint
   100.0 200.0 6.0 15
   160.0 200.0 6.0 10
   160.0 250.0 6.0 10
   ```

3. Restart the server with `--race-course .\course.txt` in PowerShell or `--race-course ./course.txt` on Linux. Keep your existing server arguments. Share the start location and route landmarks with drivers so they can find the course in game.
4. Have at least two players join with separate cars and follow the [racing instructions](PLAYING.md#race-with-friends). The server keeps the most recent standings until it restarts or another race finishes.

### Create a cooperative mission

1. Choose two or more locations the whole party can reach. At each location use `/race where` at opposite corners to record the coordinates. Allow enough height for stairs, uneven terrain, or vehicles. Give each location a recognizable name.
2. Save a UTF-8 file called `mission.txt`. Put the mission title on the first line and write an objective on each following line. This example shows the file format. Replace the coordinates with your own.

   ```text
   Harbor patrol
   Rally at the pier | 450 260 -2 490 290 12
   Regroup by the warehouse | 510 300 -2 540 335 12
   ```

   The six numbers are `min_x min_y min_z max_x max_y max_z`. Each minimum must be below its corresponding maximum. The file supports 2 to 24 objectives. Names can use up to 48 UTF-8 bytes. Lines starting with `#` are comments.

3. Restart the server with `--mission .\mission.txt` in PowerShell or `--mission ./mission.txt` on Linux. Share landmarks for the objectives with players.
4. Have at least two players follow the [player mission instructions](PLAYING.md#run-a-cooperative-mission). One party runs the course at a time. All members must gather inside each objective together for three seconds, in the order listed in the file. The server keeps the last result until another run ends or the server restarts.

### Run unattended on Linux with systemd

The examples assume a systemd host and the extracted **Linux x64** server bundle. Create a dedicated service user, install the binary, and start the bundled server unit.

```bash
sudo useradd --system --user-group --shell /usr/sbin/nologin larp-online
sudo install -d -m 0755 /opt/larp-online
sudo install -m 0755 larp-online-server /opt/larp-online/larp-online-server
sudo install -m 0644 hosting/larp-online-server.service /etc/systemd/system/larp-online-server.service
sudo systemctl daemon-reload
sudo systemctl enable --now larp-online-server
sudo journalctl -u larp-online-server -n 25 --no-pager
```

The unit binds UDP 7788 and keeps the certificate under `/var/lib/larp-online`. Use `sudo systemctl edit larp-online-server` to customize it. For example, this override starts a public game server behind your relay.

```ini
[Service]
EnvironmentFile=/etc/larp-online/relay.env
ExecStart=
ExecStart=/opt/larp-online/larp-online-server --bind 127.0.0.1:7788 --dir /var/lib/larp-online --relay relay.example.com:7790 --public --no-pvp
```

Create `/etc/larp-online/relay.env` as a root-owned file with mode `0600` and one `LARP_ONLINE_RELAY_TOKEN=YOUR_SHARED_TOKEN` line. On the relay machine, install the same token file, binary, and its unit. If the account or directories already exist, reuse them.

```bash
sudo install -m 0755 larp-online-relay /opt/larp-online/larp-online-relay
sudo install -m 0644 hosting/larp-online-relay.service /etc/systemd/system/larp-online-relay.service
sudo systemctl daemon-reload
sudo systemctl enable --now larp-online-relay
sudo journalctl -u larp-online-relay -n 25 --no-pager
```

The relay needs the same two UDP firewall rules as a foreground relay. Restart the affected service after changing its configuration or token.

## List a public server

1. Use an approved public relay or tunnel. Start the server with `--public --no-pvp`, a `--relay` or `--tunnel-address` value, and a capacity between one and eight. Leave password and whitelist unset for a directory listing.
2. Create an entry using the **player-facing relay endpoint**. The example below requires your actual hostname and printed fingerprint.

   ```json
   [
     {
       "name": "Example Free Roam",
       "address": "relay.example.com:7789",
       "fingerprint": "PASTE_THE_64_HEX_DIGIT_FINGERPRINT",
       "region": "US Central",
       "max_players": 8,
       "rules": "Free roam, PvP disabled."
     }
   ]
   ```

3. From the host machine, use `larp-online-list-check HOST_PUBLIC_IP my-entry.json` to check the entry against every public IP the host uses. On Windows, add `.exe` to the executable. Use the host IP only in this local check. Submit the entry to [the registry](../server-directory/registry.json) by pull request and coordinate with maintainers to approve the relay endpoint.
4. After the review is merged, the directory checks the registered fingerprint and public opt-in over QUIC. It also checks the protocol and capacity. Eligible servers appear in `/servers` and the [published feed](https://raw.githubusercontent.com/smacket-dev/LarpOnline/server-list/servers.json) after the next refresh.
