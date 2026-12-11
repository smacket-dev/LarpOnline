# Larp Online

Larp Online is a community free-roam multiplayer mod for Larp. Friends can join a server, see each other's characters, chat, and synchronize in-game time and weather. You can host a private session directly or join a server from the public directory.

## Download and install

1. Download `larp-online-playtest-windows-x64.zip` from [GitHub Releases](https://github.com/smacket-dev/LarpOnline/releases). It includes the mod, server tools, config template, and guides. Linux x64 hosts can use the separate server bundle.
2. Use Windows x64 with a working [Larp](https://github.com/larpcity/larp) installation and the supported Xbox Series master game build with hash prefix `b99f876b74d4a77f`.
3. Extract the ZIP and put `larp_online.dll` in `Larp\mods`. Launch Larp once to create `larp_online.ini` beside the DLL.
4. Load into free roam. Follow the [player guide](docs/PLAYING.md) to browse the directory or join a friend.

Press **F1** to toggle the Online HUD and **F2** to switch between story and the configured server. On a Larp build with overlay input capture, **F3** opens chat and **F4** starts a slash command. The Windows ZIP includes a [PowerShell command helper](docs/PLAYING.md#send-commands-from-powershell) for other Larp builds. Use the server and DLL from the same release.

With the compatible host build, open **LARP ONLINE** from the game's pause screen. [Pause hint setup](docs/LARP-PAUSE-HINT.md)

## Server directory

The hosting guide covers LAN sessions, remote friends, headless servers, relays, street races, and directory submissions. The directory checks submitted entries with a pinned certificate before listing them. [Hosting guide](docs/HOSTING.md) · [Server list](https://raw.githubusercontent.com/smacket-dev/LarpOnline/server-list/servers.json)

## Playtest status

Two game clients have exchanged movement and chat, rendered each other, and shared time and weather. Hosts can also configure street races, event arenas, and optional position checkpoints. Shared vehicle handoff, live race and combat acceptance, and public discovery with a live listed server still need testing. Public servers run with PvP disabled. [Design and test notes](DESIGN.md)

The repository contains the mod, server, relay, and their source. Players bring their own supported game installation. The project is licensed under [GPL-3.0-or-later](LICENSE).
