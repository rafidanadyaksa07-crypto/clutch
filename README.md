# Clutch

Automatic game clips for Windows, built to stay out of the game's way.

Download `Clutch.exe` from the [newest release](https://github.com/rafidanadyaksa07-crypto/clutch/releases/latest),
put it in a folder of its own and run it. A small recorder sits in the tray; the window can be closed at any time.

## How clips are made

| Game | Kills are noticed by |
| --- | --- |
| Counter-Strike 2 | Valve's official Game State Integration (press **Connect** in the Games tab) |
| Rainbow Six Siege, Valorant, Apex Legends, Overwatch 2, other games set to **Clip kills** | Reading the kill feed on screen. Needs your in-game name in the Games tab |
| Anything on the list | `Alt+F8` saves the last 30 seconds |

Clutch looks through your Steam, Epic, Ubisoft and Riot libraries each time it starts and adds the
games it finds. They begin with the hotkey only, since their kill feeds are not known; choose **Clip
kills** in the Games tab for games that show one. A found game you remove stays removed.
Your Valorant name is filled in from the Riot Client's log. Siege needs yours typed in once.

Each game has its own choice of what to clip:

- **Highlights** (default for Siege, CS2 and Valorant): multikills, aces, and kills that win the round.
- **Only kills that win the round**: your team wins within 10 seconds of your last kill, and you did
  not die after it.
- **Every kill** (default for games without rounds).

Siege and Valorant wins are read from the message on screen. If they are missed, open **If round wins
are missed** in the Games tab: it shows the text that was read, and lets you change the words and area.

Kills close together become one clip. Clips go to `Videos\Clutch\<game>`.

If kills are missed, open **If kills are missed** in the Games tab. After a match it shows the text
that was read, so you can see whether the area needs moving.

## Sending clips to Discord

Press **Send to Discord** on a clip. The first time, paste a webhook link under **Discord** in
Settings. You get one in Discord on a server you manage: Edit Channel, Integrations, Webhooks, New
Webhook, Copy Webhook URL. Keep it private: anyone who has it can post in that channel.

Discord takes files up to 10 MB, so bigger clips are sent as a smaller copy. Your own clip keeps its
full quality. Nothing is sent unless you press the button.

## Siege tips

The **Siege tips** tab has general advice, step-by-step strats, a page for every ranked map, and what
to ban.

- While you play Siege, Clutch reads the map's name from the screen and opens that map's page. Keep
  the window on a second monitor, or switch to it between rounds.
- During the map ban phase it suggests which map to ban. Mark the maps you dislike under **Bans**.

All of the text is in `data/siege.json`. Clutch downloads the newest version of that file from this
repository when its window opens, at most every six hours; turn this off in Settings. To change the
tips, edit the file, set `updated` to today's date, run `.\build.ps1 test` and push to `main`.

## Updates

Every code change pushed to `main` is tested and built by GitHub and published as a release. Clutch
checks for a new one when it starts and every six hours, installs it, and restarts when no game is
being recorded. The **Updates** tab shows the latest pushes, has a button to check right away, and a
switch to turn automatic updates off. A download is only used if it is complete and starts.

Anyone who can push to `main` can change the program on every PC that runs it, so keep the GitHub
account safe. Changes to `data/siege.json` alone do not make a new version; tips have their own update.

## Why it is light

- Capture, colour conversion and encoding run on the GPU that drives the monitor, using its
  dedicated video hardware. On laptops where that is the integrated GPU, the gaming GPU is left alone.
- Frames never pass through normal memory. Only the finished, compressed video does.
- Recent footage stays in memory; the disk is used only when a clip is saved. Saving repackages the
  video without re-encoding, so there is no quality loss.
- Pictures that did not change are not encoded. Recording stops when the game is not in front.
- The window is a separate process, so it costs nothing while closed.

Nothing is injected into games, and their processes are never opened.

## Known limits

- Full-screen OpenGL games can bypass Windows' capture and give few or no frames; use windowed mode.
  DirectX games are not affected.
- Switching away from the game for more than 3 seconds discards the buffered footage.

## Building

`.\build.ps1` builds to `target\release`. `.\build.ps1 test` runs the tests. `tools\e2e.ps1` records a
fake game with the real recorder and checks the clip (`.\build.ps1 build --release --examples` first).

Settings and the log are in `%APPDATA%\Clutch`.
