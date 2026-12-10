# Larp Online design draft

## Protocol 8 playtest — 2026-12-10

- An isolated Series X client joined a pinned loopback server, exchanged chat with a bot, entered free roam, and sent movement snapshots. The game blocked a story-save write while online. Switching to story restored the recorded position and the bot saw the clean leave.
- After rejoining, a nearby bot created an owned remote character. A six-second snapshot pause despawned it after roughly a second, and updates from the same peer spawned its replacement. The client rendered the overlay surface and its clock and weather commands set 17:45 and rain. The bot received both world updates.
- A vehicle bot spawned a native vehicle proxy and its driver. With a six-second pause, the driver despawned, remote control was released, and the proxy was deleted. Both spawned again after the same peer resumed sending snapshots.
- Each isolated profile can now stage its own mod DLL, INI, and log. The launcher also accepts a gamepad input script and can set the emulated console and card memory budget for a second client.
- A Series S guest launched beside the Series X client with a 4 GiB card budget. Both game clients signed in, exchanged chat and free-roam positions, and spawned each other's characters when they came within range. The guest applied the host's clock and rain. On leave, the guest removed the host's character and restored its story position, and the host cleaned up the guest's character. The guest was closed when system commit headroom reached roughly 1.6 GiB. Shared vehicle controls and on-screen gait and overlay review still need verification. All 13 original story save and storage hashes matched the pre-test snapshot.
- The server now chooses damage from the shooter's latest reported weapon, and validates the target against fresh snapshots, the aim cone, and a per-shooter cooldown. Public PvP remains disabled pending stronger movement, weapon, and line-of-sight authority. Live combat acceptance is still open.

## Current playtest status — 2026-12-09

The Windows x64 playtest setup is in [PLAYTEST.md](PLAYTEST.md). The live tests in this section used protocol 7.

- A Series X game client on an isolated save profile joined a fingerprint-pinned local relay, received position updates from a bot, exchanged chat with it, and left cleanly. The original story profile was outside the test runtime.
- The ambient-class factory path (`CreatePed`, flag 0) spawned owned characters in free roam. A five-second snapshot pause removed the character after roughly one second and spawned a replacement on the same peer connection. Leaving removed the last character and restored the story position. A separate read of the owned character's position tracked the bot's circle without a jump at a coordinate-cell boundary.
- A bot driving on the local relay produced both a native vehicle proxy and an owned character. Both went away during a pause, came back on resume, and were removed on return to story. Two-human riding and driver handoff still need a live check.
- The game accepted clock and weather commands for 17:45 and rain. The bot received the same values over the relay. The overlay initialized on the game window and F9 toggled it; the refreshed viewport-aware renderer is installed but needs a game restart and visual check. On-screen gait and applying world state on a second game client still need a human check.
- The relay, server status query, and pinned client have loopback coverage. A client can browse a configured HTTPS list and join a numbered entry. A hosted GitHub list and its maintenance workflow still need a publication destination.
- The packaged build repeated the pinned join, chat, and clean leave. In free roam it joined a numbered entry from a local list, removed and recreated the moving vehicle and character after a snapshot pause, then removed both on return to story before restoring the player's position. The source extracted from the package passed all 52 release tests.
- A local passenger test used a spawned vehicle and the packaged build. The game's seat query confirmed the local character in seat 1, then confirmed the vehicle and seat cleared on exit. The test vehicle was deleted afterward. A single game process committed about 24 GiB with about 12 GiB of system commit headroom, so a second Series X game client was outside this playtest.
- Public-readiness hardening now caps a world at eight players, bounds per-IP rate-limit state, throttles status probes, authenticates relay registration with a challenge and shared HMAC token, and rejects public PvP until hit validation is server-authoritative. The client also rejects server-list entries advertising more than eight players. These checks are source-verified but still need a Windows release test; they do not publish or host a list.
- Player snapshots now carry the validated loaded-model token and remote owned peds use that model when it is already loaded. If it is not loaded, the existing nearby-person stand-in remains the fallback; model streaming and visual fidelity still need a live game check.

The notes below record earlier prototypes and experiments.

Status: 2026-12-07. M0 done: `larp_online.dll` loads from `Larp\mods\`, finds the title and
identifies the build (`Larp\mods\larp_online.log`); the relay can be checked with `larp-online-bot --probe`.
M1 done: the player's ped (vtable rva `0x651c380`, world position at +0x90) was found with
`larp-online-probe` (snap / moved / still / near / owners / chain / resolve). The mod reaches it
through pointer chains from the title's `.data` (`builds.rs`), checking the vtable, and logs its
position once a second. Chain `[[title+0x74db168]+0x38]` is the local-player root: it survives restarts
(with the ped at a different address) and follows a character switch. The tick: the game state machine's
dispatcher calls the in-world update (rva `0x812620`) from `0x53ec03b`; the mod repoints that `e8 rel32`
through a stub near the title (main thread held during the 4-byte patch) and counts about 22–30 calls
a second in the world, which is the frame rate.
M2 done: `larp-online-net` (protocol, QUIC client and relay, TLS with a self-signed server certificate
pinned by fingerprint), `larp-online-server` and `larp-online-bot`. The mod reads `larp_online.ini`, publishes
the player's position from the tick, sends it at 20 Hz and logs the others'. Checked in game against a
local server and the bot: each side logged the other's position.
M3 started: looking for the script-command table. Not found as: a static `{hash, handler}` table in
`.rdata`/`.data` (16–32-byte entries); plain or index-rotated handler arrays in the heap; a
rotate-then-call in code; a hash-table registry in the heap (`hashptrs`: the densest `{hash, .text}`
clusters are about 230 entries of 48-byte metadata records, not thousands of commands). The 648-entry
`.rdata` table that looked like handlers is a vtable. Sampling every thread (`hot`) put none of the 36
large switches on a live stack, so the interpreter is not a plain jump-table switch either.
Transform test (2026-12-07): a ped's world position at +0x90 is a copy, rewritten every frame. The
authoritative one is the 16-byte block at +0x80: local x, y, z plus a packed cell (x and y as i16,
32 m cells; world = local + 32 × cell, cell = round(world / 32)). Writing that block moved the player
visibly. A write from outside the game thread raced a re-centering and landed a cell off; the mod now
writes all 16 bytes from the tick (`goto`). Raw writes move the gameplay position, but the other copies
(physics, render) only catch up when the ped moves on its own. A hardware write watchpoint (`watch
ped+80` in `larp_online.cmd`) found the engine's set-matrix at `t+0xdb8cc0` (rcx = entity, rdx = 64-byte
matrix; stores entity +0x50..+0x8f and marks the entity moved). Calling it from the tick moved the
player for real: the story-return warp (16 m) held and showed on screen. A 3 m `place` was undone the
next frame; still unexplained (controller correction, or timing). Note for testing: while the game
window is in the background larp presents no frames, so on-screen checks need the window in front.
Mode switching (story ⇄ online, `online`/`story` commands) checked in game: join, positions, a clean
leave seen at once by the bot, and the return to the story position.
Ped creation (static, 2026-12-07): the ped constructor is `t+0xa845f0(this, type)` (base constructor
`t+0x53511f0`, vtable rva `0x651c380`, `type` byte at +0x155, a population type). Six creation paths
call it with types 6, 7, 9, 9, 10 and one more: in `t+0xb7250`, `t+0xb9230`, `t+0x31a940`, `t+0xa84390`,
`t+0xdd18c0` and `t+0x4663fd0`. `t+0xdd18c0` copies the transform and model from an existing entity, then
takes a ped from the pool at `title+0x9e40a50` (a lock-free free list): possibly a clone. The game's own
code unpacks the position block as i16 cells × a constant, which confirms the layout above.
The character-switch watchpoint found only a generic three-slot setter (`t+0x4ed0120`, a "focus
entity" slot at `title+0x74db148 + 0x20`), not creation: the protagonists already exist.
Execute breakpoint on the constructor (`watchx title+a845f0`, a minute of play): five of the six
paths ran (types 9, 10, 6, 6, 7). `t+0xa84390` is a ped factory: it allocates a 64-byte helper, takes
a ped from the pool, constructs it (type 6), sets it up from its `rdx` argument at an identity matrix
(`t+0x542c750`, `t+0xa84620`) and returns it. It is a virtual method (`vtable[1]`) of a factory object
at `ctx+0x218`, called from `t+0xa84010` with: `rdx` an archetype from a map-data record (type byte 6,
archetypes at +0x70, flags at +0x88), `r8d` an index, `r9` an out flag, and four flags on the stack.
Next: capture real factory calls (registers and stack arguments), replay one from the tick to create
a ped, find what puts a new ped into the world, then place it with the set-matrix.
Earlier options: (a) engine side: watch writes to the player root during a character switch to find
the code that creates or activates a ped; (b) test whether writing a ped's transform from the tick
sticks, which puppets need whichever way they are spawned.

## Goal

A few friends (2–8) are in the same free-roam world. They see each other's characters,
drive and ride together, and chat. One of them, or a small VPS, hosts the server.

Later goal (added 2026-12-07, the user's call): a **public server list**, distributed through
GitHub, so anyone can host a server and players can find it. See M7 for what has to be true first.

Private, friends-only hosting stays a first-class option, and the default:
- A server is never listed unless its host opts in, and leaving the list takes one change.
- A private server works with no GitHub, list or relay involved: friends join by address and
  fingerprint, or an invite code, as today.
- Private servers can require a whitelist or password, and nothing about them is reported
  anywhere.
- The client works without the browser; joining a private server never needs the public list
  to be reachable.

This is not GTA Online. It never talks to Rockstar or Xbox Live services, it needs no
online content, and it reads nothing from the encrypted archives. Each player runs their
own copy of the game in single player, and the mod keeps the copies in step.

## Shape

```
 friend A                          host (friend or VPS)                   friend B
 larp.exe ─ mods\larp_online.dll  ⇄  larp-online-server (UDP, ~1 core)  ⇄  larp.exe ─ mods\larp_online.dll
```

- **Client: `larp_online.dll`.** larp already loads every `.dll`/`.asi` in `mods\` (`apps/larp/src/mods.rs`),
  so the client ships as a mod. It needs no changes to larp and lives in its own repository, not in
  `larpcity/larp`.
  - Mods load before the title image is mapped. The DLL waits for the title module (a
    `LdrRegisterDllNotification` callback, or polling), checks its build hash, then installs detours.
  - larp's `net.rs` sandbox only vets the title's own Winsock/WinHTTP imports. A mod calling
    `ws2_32` itself is not restricted, so the game stays sealed off while the mod can talk to the server.
- **Server: `larp-online-server`.** A small Rust binary with no game code or game data in it. It relays
  state, tracks who owns what, and holds the shared clock, weather and chat.
- **Connecting.** By IP:port. When the host can't forward a port, use Tailscale or ZeroTier rather than
  building our own NAT traversal (later: UPnP, then an optional relay).

## Modes: story and online

The goal is a separate online mode for GTA VI, in the spirit of GTA Online but built by us: our own
server, our own rules, nothing from Rockstar's services or GTA Online's content. Story and online stay
independent, and a player switches either way whenever they like, without restarting.

- **Story** is the default. The mod stays off the network and the game is plain single player.
- **Online** joins a server. Going online remembers where the player was in story; going back to story
  leaves the server (the others see the player go), removes the other players' puppets, and puts the
  player back where story left off.
- **Separate progress.** Online state belongs to the server, per player: character, position, later
  money and items. The story save must not change while online: the mod will block saving while online
  (the save path is still to be found, by the same watchpoint method as the set-matrix).
- **Switching today:** `online` / `story` in `larp_online.cmd`, and `mode = story | online` in
  `larp_online.ini` for the start. To switch relays during play, return to story, save the updated
  address and fingerprint in `larp_online.ini`, and issue `online` again. A hotkey and in-game menu
  are planned for M5.
- **Open:** an online world without story missions and scripted events (the "suspend story scripts"
  question below), and an online character separate from the story protagonists.

## Netcode (v1)

The model is client-owned and server-relayed. It is simple, tolerant of lag, and has no anti-cheat,
which is fine among friends.

| What | Owner | Rate | Notes |
|---|---|---|---|
| Your character: position, heading, velocity, movement and aim state, model | you | 20 Hz | others interpolate about 100 ms behind |
| A vehicle you drive: position, rotation, velocity, steering, lights, damage summary | its driver | 20 Hz | ownership moves to whoever drives; passengers attach to the seat |
| Time of day, weather | server | 1 Hz | clients force them locally |
| Chat, join and leave, spawn and despawn | server | reliable | on an ordered channel |
| Traffic, pedestrians, police, missions | local only | — | **not synced in v1**: each player's world populates itself |

Transport: UDP, one unreliable channel for snapshots and one reliable ordered channel for events.
The candidates are `quinn` (QUIC: encryption and reliability built in) or a thin custom layer over
`std::net::UdpSocket`. My pick is QUIC (`quinn`) so encryption isn't a later rewrite.

## The hard part: hooks into the game

Everything that touches the game is per-build reverse engineering of the executable,
`game_scarlett_master.exe`. It is not encrypted, so none of this needs the archives. larp already has
the pieces for it: a table of offsets and expected entry bytes per build hash (`larp-game/src/hooks.rs`),
the loader's detours, and `iced-x86` for searching code.

What the mod needs from the game, in build order:

1. **A per-frame tick on the game thread.** Spawning or moving entities from another thread will crash.
   Candidates: the main game loop's update function, or a hook on the script VM's per-thread update.
2. **The local player's character and its transform.** Find them by scanning memory in a running
   larp session for coordinates (Cheat Engine-style: move, rescan), then trace back to a stable root
   such as a player-info global or a "get player ped" function.
3. **The script engine's function table.** This gives the most leverage. In RAGE titles, script commands
   (create a character, set coordinates, set heading, task commands, create a vehicle, delete an entity)
   are registered at startup in a table keyed by hash. Hooking the registration call gives us callable
   function pointers for all of them at once. FiveM and similar mods for GTA V work this way. The
   registration code is in the unencrypted executable.
4. **Remote players as puppets.** Spawn a character with the remote player's model, turn off its AI,
   and each tick set its position and heading from the interpolated snapshot. After that, drive its
   animations: first through script task commands, later through the movement system directly.
5. **Vehicles.** Spawn by model hash, put the puppet in a seat, and apply the snapshot's transform and
   velocity.

Pin every offset to the build hash, as larp does. On an unknown build, the mod logs it and stays off
rather than guessing.

## Milestones

| # | Deliverable | Proves |
|---|---|---|
| M0 | `larp_online.dll` loads from `mods\`, finds the title module, matches the build hash, logs it | the mod plumbing |
| M1 | game-thread tick hook; local player position written to the log once a second | hooks 1 and 2 |
| M2 | server plus client: two larp instances (two PCs, or one PC with two instances if that works) exchange positions and log each other's | networking end to end |
| M3 | remote player shown as a spawned, AI-off character that follows the snapshots | hooks 3 and 4: **first "it works" moment** |
| M4 | vehicles: drive, and ride as a passenger | hook 5 |
| M5 | chat overlay, synced time and weather, join and leave | quality of life |
| M6 | weapons and damage between players | event sync and hit reporting |
| M7 | public server list: opt-in listing, a server browser in the client, the list published from GitHub | strangers can find and join servers safely |
| later | shared traffic and pedestrians, shared missions or activities | the hard 80% |

### M7: public server list

**How it works.** The list is a file in a public GitHub repository (for example `servers.json`),
not a live service anyone has to run:
- A host who wants to be listed opens a pull request (or a GitHub Action does it from a form
  issue). The entry has name, region, address (or relay id), fingerprint, max players and
  rules.
- The default branch stores reviewed entries and approved relay endpoints. A scheduled GitHub Action
  verifies opt-in, protocol, and capacity through a certificate-pinned QUIC query. The generated
  `server-list` branch contains the current `servers.json` and excludes endpoints that fail validation.
- The client's browser downloads the raw file from GitHub, shows the servers with live pings,
  and joins with the listed fingerprint pinned, the same check as today.
- No master server to keep up or to be a single point of failure; moderation is merging or
  reverting pull requests.

**Hiding the host's IP (required for listing).** Like Minecraft hosts using a tunnel such as
playit.gg, a listed server is never reached at the host's own address. Players connect to a
relay, and the relay forwards to the host over a connection the host opened outward, so the
host needs no port forwarding and its IP is never published.
- *Relay:* a `larp-online-relay` program anyone can run on a VPS (the project can list a few
  trusted ones). The host's server connects out to it and gets a public name such as
  `swift-otter-42.relay.example:7788`. Players see only the relay's address, and the host's IP
  is known only to the relay operator. The relay forwards QUIC packets without decrypting them:
  the fingerprint still pins the host's server end to end, so a relay can't read or impersonate
  it. Host registration is challenge-authenticated with a shared 32–128-byte environment
  token; the token is not sent to the relay.
- *Third-party tunnels:* a host may use playit.gg, ngrok or a similar UDP tunnel instead; the
  listing then holds the tunnel's address.

Safeguards, so nobody exposes a home IP by mistake:
- `--public` (listing) refuses to start without `--relay` or `--tunnel-address`. There is no
  flag to list a raw address.
- The host-side checker rejects an endpoint that resolves to the host IP supplied locally by the
  operator. The directory workflow requires an independently reviewed, exact relay endpoint and
  resolves it to public addresses before it makes any network requests. The host's IP stays off the
  registry and out of workflow inputs.
- The server's status reply and every protocol message carry no addresses: not the host's,
  not other players'.
- Private servers aren't affected: joining a friend by address works as today, and its docs
  recommend a tunnel or Tailscale there too.
- The first run of `--public` prints a plain warning: what is published, and that the relay
  operator can see the host's IP.

**Before anything is listed publicly:**
- *Hosts:* the relay and safeguards above.
- *The server:* strict limits on message sizes, connections per IP and handshake rate; fuzzed
  protocol decoding; runs unprivileged; kick, ban and whitelist commands.
- *Players:* the protocol carries game state only. A server can never send files, code or
  mods. Treat every listed server as untrusted.
- *Authority:* once money or combat exist, the server decides them (hit checks, balances), or
  public servers are open to cheating.
- *Versioning:* the client and server check a protocol version and the game build, and refuse
  a mismatch with a clear message.
- *The repository:* offsets and signatures only, never game data, kit text or anything from
  `findings\` (the ground rules below apply in full).

**Publication destination.** The project owner approved `smacket-dev/LarpOnline` for source,
mod releases, and the public directory on December 10, 2026. The first externally reachable relay
still needs to pass the opt-in and publication checks.

**Implementation boundary.** M0-M5 have individual in-game or loopback
coverage as recorded above; M6 combat is implemented but has not had a two-human playtest. M7's
server browser, status query, fingerprint pinning, relay/tunnel requirement, host admin commands,
private-list separation, authenticated relay registration, and scheduled feed generation are implemented.
The feed verifier was tested over loopback through the project's authenticated relay. The publisher
was tested against a local Git remote. Public discovery needs an externally reachable approved relay
to verify a published listing end to end. Public PvP remains disabled
while movement, weapons, and line-of-sight authority are incomplete. The remaining live checks cover
both players sharing one vehicle, driver handoff, gait, and on-screen overlay review. W5 detects entry into user-configured `PlayerInBounds` regions and relays
the zone ID to peers on protocol 8; its parser, retry behavior, and loopback transport are covered
by tests. It loads the TSV from a user-configured path and ships no game data. In-game visual
acceptance is pending, and entry into a load-bound is not yet verified as equivalent to the game's
actual secret-completion event. W1-W4 and W6 still need verified game hooks and playtests. The
heuristic scan's candidate at RVA `0x55dcc0c` is C runtime cleanup registration. Following its callee
through the import table reaches `_crt_atexit` and `_register_onexit_function`, which rules out that
path for W7. The native-hash map and a safe call path are still open. These external
prerequisites are not marked complete by code-only tests. On Windows x64,
`cargo check --workspace --all-targets --locked` and `cargo test --workspace --locked` pass.

**M5 UI boundary.** The current overlay is a separate, click-through Win32 layered surface. It uses
system fonts and project-rendered panels, not copied game assets. The decoded native interface
library includes HUD prompt APIs, but this mod has no verified native-call bridge or prompt lifecycle;
do not call them through guessed hashes or offsets. Replacing status/control hints with native prompts
remains follow-up work after W7 maps a safe game-thread call path. The renderer now accounts for a
centered widescreen viewport in a portrait client window, constrains panels to the safe area, and logs
the first successful layered presentation or a Win32 presentation error.

### World features (after M3; each needs the native layer)

Leads come from the user's local findings at `C:\Games\GTA VI\findings\`. That folder holds
decoded game data: reference it by path only and never copy any of it into this repo. Every
lead is unverified until we see it in game.

| Id | Feature | Lead | Needs |
|---|---|---|---|
| W1 | Multiplayer activities: race each other in street or drone races, play golf or pool together | the shared activity library `0x7CCF416188A4BC1F` (23 story importers) | hooks into the activity's entry points; syncing the activity state |
| W2 | Server admin door control: unlock, open, close | door IDs from the puzzle, bunker and lab scripts; `int_lab_2` has 14 doors locked at start | a door native or the door system's object |
| W3 | Open the boarded-up buildings and cooldown blockers for exploring and hangouts | 15 blocker maps, 41 placements, in `decoded-barriers-and-restricted-areas.json` | removing or hiding map entities |
| W4 | Restricted zones as PvP or race arenas, with no wanted level from entering | air truck, beach, penthouse and mtl_pain shapes | wanted-level control; area triggers on the server |
| W5 | Secrets tracker overlay; online, show the other players when someone enters a configured secret region | user-provided TSV of bounded `PlayerInBounds` zones | position (M1), overlay (M5), and reliable protocol event; exact secret-completion semantics still need in-game verification |
| W6 | Private lobbies and custom missions in the unused test interiors | `int_tst_1` to `int_tst_3`: 9 rooms, 323 entities | loading an interior; teleporting players |
| W7 | Native-hash map: find which natives the scripts call, to build the M2 and M3 hooks | the native interface library `0xE8BBB61C255327B4` (743 importers) | read the already-decoded output; no decryption by us |

W7 helps M2 and M3 directly, so do it first. W5 is the cheapest feature after that. W1 is
the biggest online win.

## Ground rules

- Never contact Rockstar or Xbox Live services, and never fake an entitlement or ticket.
- No Xbox Live protocol work: the transport is plain Winsock and QUIC. Kit-derived details may be used
  where they help (authorized), with care to keep kit text out of public code and posts.
- No game data in the repository: offsets and byte signatures only (larp's own rule #1).
- Its own repository, separate from `larpcity/larp`, unless the larp maintainers want it.
- Story progress: run online on a separate save profile, with autosave off by default, so puppets
  and forced weather can't corrupt a real save.

## Open questions

- Does the story world have a free-roam state that doesn't fight puppets (mission triggers, scripted
  wanted levels)? This may need a "suspend story scripts" switch.
- Does larp run two instances on one PC? That would make M2–M3 testable alone.
- Is a C/C++ ASI or a Rust `cdylib` better for the mod? Rust matches larp and its tooling, so Rust.

### M3: borrowed stand-ins (2026-12-07)

Entity pool (`[title+0x9e40a50]`): storage, stride 0x160, capacity 6000, a u32 word per slot at +0x28
(used when all bits of the mask at +0x30 are set). One vtable (`t+0x651c380`) for every entity;
the type byte at +0x155 tells them apart (6 placed, 7, 9 dynamic with a companion, 10). The player
is type 9. `puppet.rs` lends each other player the nearest type-9 entity and moves it every frame
through set-matrix. First test: the entity it took has a physics body (entity +0x20, vtable
`t+0x6622660`, matrix at +0x90, velocity at +0xd0) and the physics step (`t+0x53e8d30`, worker
thread) copies the body back onto the entity, so it did not move. Most type-9 entities (the
player's included) have no body there; a 3 m poke to one snapped back with no write caught by a
hardware watchpoint, so their transform comes from elsewhere (the companion, or a write through
another mapping). Next build also moves the body.

Second and third tests: with the body moved too, a stand-in with a physics body (a cat the first
time) still flickered while its AI ran. For a body-less entity, `probe sample` (reads at full speed)
showed it alternating every frame between our position and a fixed home position. That home position
is the companion's position block (companion +0x70): the entity is copied from it each frame through
a path the hardware watchpoint does not see. Moving the companion holds a parked entity in place.
An AI-driven entity (a walking NPC) still drifts back, so its movement keeps a position of its own
elsewhere. Next: find where that is (search for the drifting value), or turn the borrowed entity's AI
off, or create our own ped.

`tools/relaunch.ps1` restarts the game for a test: it closes the game, installs a staged
`larp_online.dll.next`, and launches through Steam, retrying when the launcher stalls (seen once: the
wrapper ran with no PowerShell under it, until it was stopped and Steam asked again). At the start
screen, confirm (A) is Enter held for about 0.4 s; a tap is missed.

AI off (2026-12-07): `pin.rs` hooks the two functions that move a dynamic entity, the companion's
set-matrix (`t+0x11d0a0`, rcx companion, rdx matrix, r8b pass it on; the AI's movement code
`t+0x3ca1be0` commits through it) and the entity's set-matrix (`t+0xdb8cc0`). For a stand-in, both
swap in a matrix at the remote player's position, keeping the caller's rotation, whoever calls.
The entity's set-matrix was also the "invisible" writer: the watch keeps one hit per instruction
address, so the game's calls through the same function looked like ours. With both hooks, a
full-speed sample of the stand-in's position follows the bot's path with no snapping back.

People and heading (2026-12-07): stand-ins are now only people. A dynamic entity's model (companion
+0x20) holds a bounding box at +0x30 (min) and +0x40 (max). People are about 1.2 m wide and 1.9 m
tall around the hips (min z near -1.0, max z near 0.93); props, animals and vehicles fall outside.
The player's heading is read from the ped's forward row (+0x60), sent, and the stand-in gets a full
upright matrix built from it (`player::matrix`), held through the two hooks and written to the
companion (+0x40), the frames object (+0x00, +0x40) and the body (+0x90, velocity zeroed).
In game, a stand-in borrowed from 31 m away followed the bot's circle beside the player.
It kept its standing pose throughout the run.

Walk animation (2026-12-07): from `t+0x3ca1be0`, `[companion+0x9c]` is a handle resolved by
`t+0x4d9f7c0` (`0xabbeecc` / `0xabbeed8` / `0xabbeee8`) into the full `0x6ef0`-byte `CPed` pool.
`larp-online-probe trackcped` isolated `CPed+0x1490` (speed m/s), `CPed+0x14a0` (move-blend ratio),
and `CPed+0x14b0` (`CPedMotionData`: `+0x10` desiredMoveBlendRatio, `+0x20` currentMoveBlendRatio).
`pin.rs` now hooks `CPedMotionData` update (`t+0x9072e0`, 17-byte entry) alongside the matrix
hooks and drives the stand-in's move-blend ratio from the remote player's smoothed horizontal
speed (`puppet.rs`). Tested in game against `larp-online-bot`: the borrowed stand-in now plays a
walking animation as it circles the player.

Interpolation and gait test (2026-12-07): `online.rs` buffers 20 Hz snapshots and samples position
and heading 100 ms behind arrival time. `larp-online-bot --demo` cycles through walk, idle, and
sprint. In a 36-second loopback run on Series X, the stand-in's median horizontal displacement
over 250 ms windows was 1.50 m/s walking, 0.00 m/s idle, and 5.44 m/s sprinting. Its current
motion blend reached 0.79 at the walk and 2.52 at the sprint, but stayed at zero for most sprint
samples. Brief reversions of up to 4.72 m in the entity's position and NPC despawns were also
observed across the runs. Visual capture was unavailable. Smooth in-game movement and sustained
sprint animation remain open.

On the second run, the old build immediately borrowed an NPC 110 m away using walking data left
over from the first run. `puppet.rs` now clears the walking history on return to story and
requires two recent position samples before classifying candidates. A regression test covers
resuming a search after a gap. On the rebuilt DLL, the Series X client waited 1.50 s after the bot
appeared on the first join and 1.06 s after it appeared on rejoin before borrowing a stand-in.
Both joins returned cleanly to story. In that run the current motion blend held at about 0.79
while walking, 0.00 at idle, and 2.52 while sprinting. The entity position alternated between
the bot's path and a drifting trajectory, with consecutive readings up to 35 m apart. A separate
10-second run sampled the same entity's position block, world position, companion, and physics
body. All stayed within 2 m of the expected circle in 2,791 samples per transform. Those runs
left the cause of the drift open. Owned peds are still needed to remove the dependency on ambient
NPC lifetime.

Attachment trace (2026-12-07): a write watchpoint caught the engine's attachment update
(`t+0x524e470`) storing a new position directly into the borrowed entity at `t+0x524e973`.
The companion stayed on the bot's circle while the entity strayed up to 33.49 m from it in a
second trace. That NPC had a parent attachment, read through the entity's attachment record
at `entity + 0x38`, with an entity backlink at `record + 0x80` and a parent at `record + 0x88`.
Stand-in selection now skips entities with parent attachments and releases stand-ins that
become attached or whose companion changes. All 25 workspace tests passed. The new release DLL
loaded at the start screen. The in-world check and visual smoothness are pending.

Attachment fix, in-world check (2026-12-07, Codex's last task finished): with the bot's circle
next to the player, the stand-in was held for the whole run with no release; 9,191 motion updates
were replaced over the first 8 minutes. Five 1-second full-speed samples of its position block
changed 101 times (the 20 Hz snapshot rate), with a median step of 0.050 m, a maximum of
0.066 m, and no step over 0.5 m: no reversions or drift. A visual check was not possible
(another session was replacing `larp.exe` under the running game, which hides its window from
screenshots). Found in the same run: with the bot 1.2 km from the player, stand-ins were
released within 0.3 to 0.7 s of being borrowed, six in a row. An NPC moved that far out of the
streamed area despawns, and the mod borrows the next one. Stand-ins should only be placed for
players within streaming range (around `REACH`), and hidden otherwise.

Streaming range (2026-12-07): a remote player gets a stand-in only while within 120 m of the
local player (horizontally) and loses it beyond 140 m; the gap stops it flickering at the edge.
Out of range nothing is borrowed, an existing stand-in is let go, and the log says so once each
way ("player N is D m away: no stand-in ..." / "player N is in range again"). The figures are a
guess inside `REACH` (150 m): stand-ins up to 110 m away held, and ones sent 1.2 km off
despawned within a second. Unit-tested (`stand_ins_only_for_nearby_players_with_a_margin`);
the Series X loopback playtest below covered the far-to-near transitions.

Streaming range playtest (2026-12-08). The Series X client borrowed an NPC for a nearby bot.
The bot moved 1.2 km away, and the game logged a single out-of-range transition with no new
borrows while it was away. On return at 21 m, the client borrowed a walking stand-in 1.03 s
later. The second trip out of range also stopped borrowing. The client left the relay cleanly
and returned to story. The standing NPC saw no motion-hook updates, while the walking one
recorded 223 before the second exit. The exact 120 m and 140 m boundaries are covered by the
unit test. The live run used a bot and telemetry, and visual gait and two-human play remain open.

Missing snapshots (2026-12-08). A connected peer drops out of the rendered player list after
one second without a fresh snapshot, so a loading or stalled client does not leave a frozen
stand-in. The next fresh packet starts a new interpolation buffer, and duplicates do not extend
an old one. The regression test covers expiry and resumption.

Snapshot timeout playtest (2026-12-08). On Series X, `larp-online-bot --pause 12 8` stopped sending
positions for eight seconds on a single connection. The game released the bot's walking
stand-in roughly one second into the pause and borrowed the same NPC again when updates
resumed. The relay recorded one join from the bot, and the host returned to its original
story position. A separate loopback run confirmed that a second client received no updates
during a six-second pause and got updates from the same peer ID afterward. Both checks used
logs. Visual gait and a two-human session remain open.

Two remote peers (2026-12-08). A single Series X game client joined two bots on the local
relay and assigned each a different stand-in. One bot paused sending for eight seconds, lost
its stand-in, and got a new one on resuming. The other kept the same stand-in through the pause
and kept sending positions after the pausing bot was later stopped and timed out. One-second
captures after both resumed placed each stand-in within 0.30 m of its own 5 m-radius circle.
The steady bot's NPC went away or became attached after both bots were active again, and the
game found a replacement about one second later. Returning to story released the last stand-in
and restored the original story position. This run covered multiple remote peers in one game
client. A second game client and on-screen animation are still to be verified.

Relay control frames (2026-12-08). A loopback regression test holds back part of a join
message while the real client sends six movement snapshots. The old client reported a
malformed control frame after its per-tick read discarded part of the message. The client
now keeps its control reader running alongside snapshot traffic. The test verifies that
the complete join and following leave both arrive in order while movement sends continue.

Cancel a pending join (2026-12-08). Switching back to story now interrupts relay address
resolution, the QUIC handshake, or a pending welcome. An established connection still sends
a close before the network thread exits. Loopback tests reproduced the old delay with a silent
UDP socket and a relay that accepted the hello without sending a welcome. Both now return
within the two-second test limit. The clean-leave test still verifies that another client sees
the player leave. The updated DLL is staged for the next online relaunch.

Retry with edited settings (2026-12-08). Each manual `online` command reads the current
`larp_online.ini`. A parse error leaves the client in story and appears in the mod log. The
command watcher finishes returning to story before processing the next join. A release test
rejected a malformed fingerprint, then observed the client send QUIC handshake packets to two
different loopback addresses as the same file was edited between attempts.

Two-PC playtest package (2026-12-08). `tools/package-playtest.ps1` builds the Windows x64
mod, relay, and bot into `target/larp-online-playtest-windows-x64.zip` with the project source
and [host and guest instructions](PLAYTEST.md). A clean extraction produced a fresh
relay identity, and two copies of the packaged bot exchanged snapshots with its fingerprint
pinned. All 32 release tests passed from the extracted source. The host and guest game
session still needs two players.

Guest relay check (2026-12-08). `larp-online-bot --probe --pin FINGERPRINT` uses the game's
QUIC client to verify the relay's certificate and wait for a welcome. It sends no positions
and closes cleanly. The packaged command succeeded against the host PC's LAN address from
that same PC. It rejected a wrong fingerprint, required a valid pin, and exited in 5.88 s
against a silent socket. The five-second welcome deadline leaves time for connection cleanup.
The updated [playtest guide](PLAYTEST.md) includes the command for the guest PC.

Reliable chat (2026-12-08). While connected, `chat MESSAGE` in `larp_online.cmd` sends a
single line of up to 200 UTF-8 bytes. The relay assigns the sender name and ID and echoes the
line to all clients. Chat and join/leave share the ordered control stream; movement keeps
using datagrams. The game displays messages in `larp_online.log` for this prototype. A loopback
test confirmed ordered, correctly attributed chat on two clients while snapshots continued.
The installed Series X DLL also sent two lines from its command file at the title screen, and
both its log and the second client logged them in order. Protocol 2 requires updating the
relay and client together. An older packaged client received a clear version rejection.
The in-game overlay, clock and weather portions of M5 remain open.

Isolated M3 playtest profile (2026-12-08). `tools/launch-isolated.ps1` starts Series X with a
separate `LARP_DATA_DIR` under `target/playtest-profiles/` and reuses the shader cache. It seeds
the new profile from the local saves, storage, and settings once, then uses that copy for future
runs. `-Check` prints the installed runner's effective paths. The first launch resolved the
isolated data path and all 13 copied save and storage files matched the source by SHA-256.
This gives native spawn experiments a separate save profile for testing.

Native spawn experiment (2026-12-08). The live protagonist's model passed the registry
check, but the factory call stopped the isolated Series X session before returning. The
crash was `0x80000003` at title RVA `0x156e4c9`. The allocator had read a free-list head
of `0x1fffe` from the pool at `t+0x99aaa18`, its empty sentinel. The trace enters the
component allocation from `t+0x576ba30`. The pool header in the next run showed capacity one,
one occupied slot, and the same empty head. The experiment now checks that the factory and
the observed component allocator pools have usable free entries before calling the engine.
The guarded live retry stopped at `t+0x99aaa18` before invoking the factory, and gameplay ticks
continued. The 13 original story save and storage hashes matched after both runs. Owned
remote characters still need a creation path that avoids the one-slot allocator and a verified
despawn path.
