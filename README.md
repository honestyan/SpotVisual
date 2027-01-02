# SpotVisual — See the sound.

SpotVisual is a native Rust desktop app. It is made for Linux and also builds for [Windows and macOS](#windows-and-macos). It shows song lyrics as full-screen kinetic typography. It renders every frame on the GPU with Bevy/wgpu. While one song plays, it prepares the animation timelines for the next songs in the background.

<table>
<tr>
<td width="55%" align="center"><img src="docs/media/dual-monitor.gif" alt="Lyrics flowing across two stacked monitors as one shared canvas"><br><sub><b>Across screens</b>: a 2560×1080 monitor above a 1920×1200 laptop panel, one shared canvas</sub></td>
<td width="45%" align="center"><img src="docs/media/single-monitor.gif" alt="Kinetic lyrics on a single 1920×1200 display"><br><sub><b>One screen</b>: 1920×1200</sub></td>
</tr>
<tr>
<td align="center"><img src="docs/media/match-cut.gif" alt="Match cut: magazine pages with the sung word under a highlighter"><br><sub><b>Match cut</b>: every sung word cuts to a new printed page</sub></td>
<td align="center"><img src="docs/media/cover-card.png" alt="Title card with an album cover, the song title and the artist"><br><sub><b>Album cover</b> at the start, at the end and in instrumental parts</sub></td>
</tr>
<tr>
<td align="center"><img src="docs/media/styles.gif" alt="Four styles side by side: typewriter, neon, film credits, handwritten"><br><sub><b>More styles</b>: typewriter, neon, film credits, handwritten</sub></td>
<td align="center"><img src="docs/media/home-screen.png" alt="Home screen with a live preview on two stacked screens, the visualization, the screens and the playback source"><br><sub><b>Home screen</b> with a live preview on your own screen layout</sub></td>
</tr>
<tr>
<td align="center"><img src="docs/media/party.png" alt="Large lyrics in the colour of one singer, with the next song in the corner"><br><sub><b>Party mode</b>, with a colour for each singer of a duet</sub></td>
<td align="center"><img src="docs/media/clock.png" alt="Album cover, a large clock, the song title and the artist"><br><sub><b>Clock</b> while the music is paused</sub></td>
</tr>
<tr>
<td align="center"><img src="docs/media/3d.gif" alt="Two scenes side by side: a tunnel with lyrics on its walls, and a street between buildings made of lyrics"><br><sub><b>3D tunnel and 3D city</b>, built from the words of the song</sub></td>
<td align="center"><img src="docs/media/word-pictures.gif" alt="The word FIRE burns, the word FALL drops, the word STARS lights up"><br><sub><b>Word pictures</b>: fire burns, fall falls, stars light up</sub></td>
</tr>
<tr>
<td align="center"><img src="docs/media/new-styles.gif" alt="Four styles: comic, cut-out letters, departure board, arcade"><br><sub><b>Comic, cut-out letters, departure board, arcade</b></sub></td>
<td align="center"><img src="docs/media/ending.png" alt="Album cover drawn with all the words of the song, next to the title and the artist"><br><sub><b>Ending</b>: the words of the song form the album cover</sub></td>
</tr>
</table>

<sub>Recorded with original lyrics and a cover drawn for this page, at about 9 fps; the app itself renders at 60 fps. The first three clips come from real monitors, the others from a virtual one.</sub>

> **Name:** SpotVisual is a private working name. Spotify's branding rules do not allow app names that begin with "Spot". Pick a compliant name before you register a Spotify OAuth app or distribute anything that connects to Spotify. SpotVisual is not affiliated with or endorsed by Spotify.

## Status

| Area | State |
|---|---|
| Offline demo (3 original songs + 1 instrumental, synthesized audio) | ✅ works, no network or credentials |
| Styles (adaptive, calm, club, karaoke, magazine match cut, typewriter, neon, film credits, handwritten, 3D tunnel, 3D city, comic, cut-out letters, departure board, arcade) and colour themes (vivid, dark, mono, album cover) | ✅ unit-tested and checked in screenshots; album covers and their colours checked with a local cover, not yet with a real Spotify one |
| Word pictures, own look per song, fonts, change from song to song, ending made of words | ✅ unit-tested and checked in screenshots on virtual monitors with local songs; not yet watched in a real Spotify session |
| Japanese, Korean and Chinese lyrics | ✅ word splitting unit-tested, every new style checked in screenshots |
| Tap to sync, song offset, on-screen help, sleep timer | ✅ unit-tested and tried with simulated key presses |
| Moving with the music (Linux) | ✅ beat detection unit-tested; timing of the picture measured with a known rhythm, sound of the whole computer read on PipeWire; not yet judged by ear |
| Finding lyrics by text | ✅ unit-tested, and tried with the real LRCLIB and a simulated player |
| Keep the screen on while playing | ✅ checked on GNOME (inhibitor taken and released); other desktops untested |
| Arranging screens (position, scale, on and off) | ✅ unit-tested; dragging and the result checked on two virtual monitors, not yet on real ones |
| Duet colours | ✅ unit-tested and checked in screenshots with a duet written for this project; not yet with a real one from LRCLIB |
| Party mode, clock while paused | ✅ unit-tested and checked in screenshots; the QR code of a song not yet with a real Spotify or YouTube song |
| Phone remote | ✅ unit-tested; the page, its buttons and its QR code checked on one computer, not yet with a real phone |
| Kinetic typography: 8 MVP effects + 5 cross-screen effects, title/ambient | ✅ deterministic, unit-tested |
| Playback clock (pause/seek/drift/stale/offset) | ✅ unit-tested |
| LRC (standard + enhanced), word-level JSON, estimated word timing | ✅ unit-tested |
| Predictive scheduler (priority, dedupe, cancellation, preemption, retry/backoff) | ✅ tested with mocks and end to end |
| SQLite timeline cache (WAL, migrations, LRU, TTL, corruption recovery) | ✅ tested |
| Local playlist mode (rodio audio, PCM tap, FFT features) | ✅ tested headless; audio output depends on your device |
| Spotify metadata adapter (PKCE, keyring, `/me/player`, queue) | ✅ mock-tested; login, playback state and queue checked against the real API |
| Multi-window: single, independent, **shared canvas** across monitors | ✅ unit-tested, and checked fullscreen on a real stacked pair (HDMI 2560×1080 above eDP 1920×1200, GNOME Wayland) |
| projectM (`milkdrop` / `hybrid`, `--features projectm`) | ✅ tested with libprojectM 4.1.8 built from source, a real Mesa EGL context and both monitors. Falls back to lyrics with a notice when unavailable. |
| Desktop home screen (live preview, Spotify login, source picker, display options; Esc returns) | ✅ every page, the preview and starting and returning from the demo checked on two virtual monitors. The design is new in 0.4.0: a real login from it and the preview with MilkDrop are not tested yet. |
| LRCLIB synced lyrics for Spotify (opt-in via `synchronized_visuals_authorized`) | ✅ unit-tested against a mocked API; live lookup checked, including word-level timing. Not yet watched end to end with a real Spotify session. |
| Lyrics folder, choosing another LRCLIB match (L), per-device offsets, session log | ✅ unit-tested; not yet tried in a real Spotify session |
| Other media players (MPRIS) | ✅ tested over a private D-Bus and end to end with a simulated player that refreshes its position once per second; a real music player and Chrome were detected and followed, but their lyrics timing has not been judged by ear |
| AppImage and Arch package (`spotvisual-bin`) | ✅ AppImage built and started on Ubuntu; package built, installed and started in an Arch container. Not published on the AUR yet. |
| Windows and macOS builds | 🧪 experimental: every release is built, started and closed again on GitHub's machines. Nobody has used them on a real computer yet, so sound, several screens and the Spotify login are untested there. |
| Optional AI planner, forced alignment | ⏭ not implemented (optional or future phases) |

## Requirements (Ubuntu 24.04)

Rust is pinned by `rust-toolchain.toml` (1.98.0; Bevy 0.20.1 needs ≥ 1.97.1). The build needs these development packages:

```bash
sudo apt install build-essential pkg-config libasound2-dev libudev-dev \
  libwayland-dev libxkbcommon-dev libvulkan-dev mesa-vulkan-drivers libssl-dev libdbus-1-dev libfontconfig1-dev
# optional diagnostics
sudo apt install vulkan-tools mesa-utils
```

SpotVisual never installs packages or changes system settings for you.

## Install

Linux x86_64, one line (installs to `~/.local/bin` and adds an app-menu entry; no `sudo`, no system packages):

```bash
curl -fsSL https://raw.githubusercontent.com/honestyan/SpotVisual/main/install.sh | sh
```

The installer downloads the latest [release](https://github.com/honestyan/SpotVisual/releases), checks its SHA-256 and installs it. `SPOTVISUAL_VERSION=v0.1.0` pins a version and `PREFIX=...` changes the location. To remove it: `curl -fsSL https://raw.githubusercontent.com/honestyan/SpotVisual/main/install.sh | sh -s -- --uninstall`. You can also read [`install.sh`](install.sh) first, or download the archive from the releases page yourself.

The release build runs on desktops that already have Wayland or X11, ALSA/PipeWire and a Vulkan or OpenGL driver; run `spotvisual doctor` to check. Japanese, Korean and Chinese lyrics use the fonts installed on your system (on Ubuntu: `fonts-noto-cjk`). MilkDrop modes also need libprojectM 4 (see [projectM](#projectm-milkdrophybrid)). On other architectures, build from source (below).

**Other packages** (from version 0.3.0, on the [releases page](https://github.com/honestyan/SpotVisual/releases)):

* **AppImage:** download `SpotVisual-<version>-x86_64.AppImage`, make it executable (`chmod +x`) and run it. Nothing is installed.
* **Arch Linux:** download `PKGBUILD` into an empty folder and run `makepkg -si`.

### Windows and macOS

Experimental, on the [releases page](https://github.com/honestyan/SpotVisual/releases) from version 0.5.0. The files are not signed with a paid certificate, so both systems warn you the first time. Only continue with a file from that page.

* **Windows 10 or 11 (x86_64):** unpack `SpotVisual-<version>-windows-x86_64.zip` and open `spotvisual.exe`. If SmartScreen appears, choose *More info*, then *Run anyway*.
* **macOS 11 or later (Apple silicon and Intel):** open `SpotVisual-<version>-macos-universal.dmg` and drag SpotVisual to *Applications*. The first start is refused; allow it under *System Settings › Privacy & Security › Open Anyway*.

What works differently there:

* *Other players* is missing: it uses MPRIS, which only Linux has. Spotify, local playlists and the demo are available.
* MilkDrop is missing: the projectM part needs Linux graphics interfaces for now.
* Settings are in `%APPDATA%\spotvisual\config` on Windows and `~/Library/Application Support/spotvisual` on macOS. `spotvisual doctor` prints the exact paths. The Spotify login is kept in the Windows Credential Manager or the macOS keychain.

To build it yourself you only need [Rust](https://rustup.rs) and, on Windows, the Visual Studio C++ build tools: `cargo build --release -p spotvisual-app --bin spotvisual`.

### Build from source

Install the packages under [Requirements](#requirements-ubuntu-2404), then:

```bash
git clone https://github.com/honestyan/SpotVisual && cd SpotVisual
cargo build --release -p spotvisual-app --features projectm --bin spotvisual
install -m 0755 target/release/spotvisual ~/.local/bin/
```

## Desktop app

Run `spotvisual` with no arguments (or use the SpotVisual entry in the app menu) to open the home screen:

* **Overview:** a live preview of your style, colours and screens, drawn by the same renderer as the visuals; what to show (lyrics, or with projectM installed lyrics over MilkDrop or MilkDrop alone); which screens to use; and what to follow. *Preview* plays the built-in demo with your settings.
* **Visual styles:** style, colours, font and effect mix, and the list of songs with [their own look](#a-look-for-each-song) (see [Styles and colours](#styles-and-colours)).
* **Displays:** one screen, one picture across all of them, or a separate picture on each, and a map to arrange them (see [Arranging screens](#arranging-screens)).
* **Playback sources:** the Spotify login, [other players](#other-media-players-mpris), and [music folders and local playlists](#local-playlists).
* **Settings:** fullscreen, [party mode](#party-mode), reduced motion, the [phone remote](#phone-remote), the [sleep timer](#screen-and-sleep-timer), lyrics timing for Spotify and *Check for updates*. With that one on, SpotVisual asks GitHub for the latest version number when the home screen opens, and shows a button to its page if it is newer. It never downloads or installs anything. You can also set `check = false` under `[updates]`.

The button at the top right, or **Enter**, starts the visuals with the source you chose: Spotify, another player, a local playlist or the demo. When something is missing, such as the Spotify login, it takes you there first.

**Spotify login:** on *Playback sources*, paste the Client ID of your own Spotify app (created in the [developer dashboard](https://developer.spotify.com/dashboard) with the redirect URI `http://127.0.0.1:8888/callback`), then press *Log in with Spotify*. You sign in on Spotify's own page in your browser; SpotVisual only receives the authorization code on `127.0.0.1`, and the refresh token goes to the system keyring. *Log out* removes it; *Change app ID* lets you enter a different Client ID. What the visuals can show is described under [Spotify](#spotify-official-metadata-only).

Esc returns from the visualizer to the home screen. The Client ID, source, playlist and display choices are saved in `~/.config/spotvisual/app-state.toml`. A Client ID set by `SPOTIFY_CLIENT_ID` or `config.toml` takes precedence.

The [installer](#install) adds the app-menu entry. After a source build, create `~/.local/share/applications/spotvisual.desktop` yourself with `Exec=` pointing at the binary.

## Quick start

```bash
cargo run --release --bin spotvisual -- demo --mode lyrics            # fullscreen
cargo run --release --bin spotvisual -- demo --windowed --track-seconds 20
cargo run --release --bin spotvisual -- demo --mute                    # no audio device
cargo run --release --bin spotvisual -- doctor
```

### All commands

```bash
spotvisual demo [--mode lyrics|milkdrop|hybrid|ambient] [--layout single|independent|shared-canvas]
                [--windowed] [--reduced-motion] [--offset-ms N] [--mute] [--no-cache]
                [--simulate-stacked] [--track-seconds 36]
spotvisual run --provider local --playlist ./playlist.json [same view flags]
spotvisual run --provider local --playlist ./music [same view flags]
spotvisual run --provider spotify [same view flags]
spotvisual run --provider mpris [same view flags]    # VLC, mpv, browsers, ...
spotvisual export [--playlist ./music] --track 1 --size 1080x1920 --out clip.mp4 [--from 12.5] [--to 27.5] [--fps 30]
spotvisual doctor
spotvisual auth spotify | auth status | auth logout
spotvisual inspect --provider spotify [--show-titles]
spotvisual cache stats | cache prune | cache clear --yes
spotvisual bench [--iterations 200]          # procedural planning benchmark
```

`--layout dual-screen` is accepted as an alias for `independent`.

### Keys

| Key | Action |
|---|---|
| Enter | on the home screen: start with the chosen source |
| H or ? | show or hide all keys on the screen |
| Esc | back to the home screen, or leave fullscreen |
| F11 | toggle fullscreen |
| Q | quit |
| Tab | diagnostics overlay (FPS, frame p50/p95, clock, queue readiness, displays) |
| ← / → | visual lyrics offset −/+ 20 ms (Shift: 100 ms); the label says "earlier" or "later" |
| Ctrl + ← / → | the same, for this song only (remembered in `song-offsets.toml`) |
| A | the first line starts now: press it when the singing begins, for example after the intro of a music video (remembered for this song; Shift + A: undo) |
| T | sleep timer: 15, 30, 45, 60, 90, 120 minutes, off |
| W | tap to sync (see [below](#tap-to-sync)) |
| R | toggle reduced motion |
| V | next style; also saved as the home-screen choice |
| C | next colours; also saved as the home-screen choice |
| F | next font; also saved as the home-screen choice |
| Shift + V / C / F | the same, but for this song only (see [A look for each song](#a-look-for-each-song)) |
| D | give this song its own look, or take it away |
| B | [party mode](#party-mode) on or off |
| M | [phone remote](#phone-remote): show its QR code |
| L | Spotify and other players: use the next lyrics match for this track (remembered) |
| Shift + L | Spotify and other players: [find lyrics by text](#finding-lyrics-by-text) and pick them (remembered) |
| U | Preview saved word timing for public upload to LRCLIB |
| Alt + ← / → | the beat comes later / earlier by 20 ms (Shift: 100 ms), for speakers that play late (see [Beat](#beat)) |
| Space / media Play | play/pause (demo, local, other players; Spotify needs Premium) |
| N / P, media Next / Previous | next / previous (demo, local, other players; Spotify needs Premium) |
| [ / ] | seek −5 s / +5 s (demo, local, other players; Spotify needs Premium) |
| O / S | reorder the queue: rotate upcoming / swap the next two (demo/local) |

Spotify playback is controlled only when you press these keys or the sleep timer you set ends, through the official Web API.

## Styles and colours

Pick a **Style** and **Colours** on the home screen, press **V** and **C** during a song, or set `visualizer.preset` and `visualizer.theme` in `config.toml`:

* `adaptive` (default) mixes effects by line density, repetition and emphasis, with karaoke and match cut lines at random among them. It also follows the song: lines that come back as a group are treated as the chorus, which gets the bigger effects and the same look every time, while verses stay calmer. Songs without such repeats use the plain mix. `calm` keeps to slow editorial effects. `energetic` ("Club" on the home screen) favours punchy ones.
* `karaoke`: one steady line at a time. The sung word is highlighted, a rule follows the singing and the next line is previewed below. The palette stays the same for the whole song.
* `match_cut`: a text match cut in the style of a printed magazine. A paragraph of the song's own lines, in a serif face, has the sung word under a highlighter in the centre. The title and artist run up the side as a vertical headline, with small print around them, and the print blurs toward the edges. Every word cuts to a new layout, with its own slight tilt and zoom, that has the next word in the same spot. In `shared-canvas` the other monitors show the headline and more of the text. The paper never flashes, and reduced motion removes the tilt and zoom. Themes change the paper: `vivid` is white stock with a yellow marker, `dark` is a night page, `mono` marks words in black.
* `typewriter`: letters are typed in time with the singing and finished lines move up the page.
* `neon`: a sign whose tubes light up word by word.
* `credits` ("Film credits"): the whole song on one slow roll, with the sung line in the middle.
* `handwritten`: written letter by letter on ruled paper.
* `word_tunnel` ("3D tunnel"): the camera flies through a tunnel whose walls are the lyrics, toward the sung line.
* `city` ("3D city"): a street at night between houses made of the song's words.
* `comic`: panels, dots and bursts, with a new page for each line.
* `cut_out` ("Cut-out letters"): every letter cut from another magazine.
* `board` ("Departure board"): split flaps turn until the line is there.
* `arcade`: the words are blocks of a pixel platform game.
* **Mix:** for the first three styles, click an effect group under *Visual styles* on the home screen to use it more, and again to turn it off. In `config.toml`: `effects = { match_cut = "more", tunnel = "off" }` under `[visualizer]`.
* **Duets:** when the lyrics say who sings a line, each further singer gets a text colour of their own; lines sung together keep the usual colours (see [Lyrics formats](#lyrics-formats)).
* **Word pictures:** in the first and third style some words act out their meaning: *rain* drips, *fire* burns, *fall* drops its letters to the floor and *night* is made of stars. A short built-in list of English and Indonesian words decides this; there is no AI. Turn them off with `effects = { pictures = "off" }`.
* **Fonts:** press **F**, choose one under *Visual styles* or set `visualizer.font`: `inter` (default), `anton`, `unbounded`, `bowlby_one`, `abril_fatface`, `alfa_slab`, `righteous`, `fredoka` or `pacifico`. Styles with letters of their own, such as neon or comic, keep those.
* Themes: `vivid` (saturated posters), `dark` (light and neon text on dark), `mono` (black, white, grey), `album` (made from the song's cover).

Each song opens with a card with its cover, title and artists when there is time before the first line, and closes with one. The cover also shows during long parts without singing. A song without synced lyrics gets a show made of its title and artists.

**Album covers** come from Spotify's cover address, a cover file that a media player reports, or `cover`, `folder` or `front` (`.jpg`, `.png`) beside a local song. They are kept in memory only. Those from Spotify are always shown whole, without anything over them. No server other than `i.scdn.co` (Spotify's images) is contacted for them. Spotify's [design guidelines](https://developer.spotify.com/documentation/design) allow taking a background colour from artwork, but ask apps that show artwork to add the Spotify logo and a link back. SpotVisual does not do that yet, so settle it before you offer a build that connects to Spotify to others.

**The ending:** after the last line, the words of the song fly in and form the album cover. Covers from Spotify stay whole, as its guidelines ask: there the words form a picture in the colours of the style, which then gives way to the cover itself. When the next song is ready and both have lyrics, the last word then turns into the first word of the next song.

### A look for each song

Press **D** during a song to give it its own style, colours and font. From then on **V**, **C** and **F** change only that song, and it looks the same each time you play it. **Shift** with one of these keys does both in one step. Press **D** again to go back to the look of all other songs. *Visual styles* on the home screen lists these songs, each with a *Forget* button. They are kept in `song-looks.toml` with their title and artists, only on your computer.

### Beat

The picture makes a small push forward on each kick of the bass, and the background leans slightly toward the accent colour. Both are off in reduced motion and in karaoke and match cut.

Demo songs and local playlists bring their own sound. Spotify and other players do not hand theirs over, so there the background follows the sung words, unless you turn on **Move with the music** under *Settings* (Linux only; or `source = "system"` under `[audio]`). SpotVisual then listens to what this computer plays, and MilkDrop reacts to it too.

* It hears **everything** the computer plays, calls and other videos included, only while the visuals run. The sound is analysed in memory, never recorded and never sent anywhere. Your desktop may show its recording sign meanwhile.
* It uses `parec`, which comes with PulseAudio's tools (`pulseaudio-utils` on Ubuntu, `libpulse` on Arch) and also works with PipeWire.
* Bluetooth speakers play late and do not say how late. SpotVisual assumes 150 ms for them and 0 for everything else. If the picture moves before you hear the beat, press **Alt + ←** during a song; if it moves after it, press **Alt + →**. The value is remembered (`delay_ms` under `[audio]`).

## Party mode

For singing together from the sofa. Press **B**, turn it on under *Settings*, or set `party = true` under `[visualizer]`. Lyrics get bigger, the next song stands in the corner, and Spotify and YouTube songs get a QR code that opens the song on a guest's phone. Local songs have no link, so they get no code.

## Clock while paused

After ten seconds of pause the lyrics fade to a clock with the cover, title and artist. It goes away when the music plays again. The screen may still turn off (see [Screen and sleep timer](#screen-and-sleep-timer)).

## Phone remote

A small web page for your phone with play, pause, skip, style, colours, party mode and sleep timer. It is **off** until you turn it on under *Settings* or set `enabled = true` under `[remote]`. Then press **M** during a song and scan the QR code.

* The phone must be on the same network. The page is not reachable from the internet unless you forward the port yourself, and SpotVisual refuses to start it on a public address.
* The address has a random part that changes each time the app starts. **Anyone who has the address can use the remote**, so show the code only to people you trust with your music.
* It is plain HTTP: others on the same network who can read its traffic can see the song title and the address. Leave it off on networks you do not trust.
* If the phone cannot connect, your firewall may block port 8890. SpotVisual does not change firewall settings. When the port is taken, it uses another one; the QR code always has the right one.
* The buttons do what the keys do, so controlling Spotify needs Premium.

## Tap to sync

When the words of a song do not land where they are sung, time them yourself. Press **W** during a song that has synced lines. Tap **Space** each time the marked word is sung. **Backspace** starts the line again, **Delete** forgets all taps for the song, **W** saves and **Esc** leaves without saving. Lines you do not tap keep their old timing, so you can do one verse now and the rest later. The times are kept in `tapped-words.json` in the data folder, without the text of the lyrics, and are used whenever the same lyrics play again.

Press **U** to review an LRCLIB submission after saving taps. Use **↑** and **↓** to review the primary lyrics and timing line by line. **Esc** cancels without uploading. **Enter** publishes the displayed song metadata and lyrics. Uploads are public and permanent; only share lyrics you have permission to publish. SpotVisual needs the song's title, artist, album and duration. It does not include your translation or romanization.

## Finding lyrics by text

When a song has no lyrics or the wrong ones, press **Shift + L**. The search starts with the artist and title as the player names them. Change the words, press **Enter** to search [LRCLIB](https://lrclib.net) again, choose with **↑** and **↓** and press **Enter** to use the lyrics. Each result shows for how long a song it was made and how far that is from yours; the closest come first. The choice is remembered for the song (**L** goes on to other matches). Your own file in the lyrics folder always wins.

It works with Spotify and other players when online lyrics are on. What you type is sent to LRCLIB.

## Screen and sleep timer

The screen stays on while music plays and may turn off again when you pause. SpotVisual asks the desktop for this and changes no settings. `keep_awake = false` under `[visualizer]` turns it off.

The sleep timer pauses the music after the chosen time, and then the screen may turn off. Set it on the home screen, with **T** during a song, or with `sleep_timer_min`. For Spotify, pausing needs Premium.

## Offset sign

`offset_ms` > 0 shows lyrics **earlier**. The lyric position is `playback_position + offset`. The clock tests check this sign.

## Local playlists

Drop a music folder onto the home screen or click **Choose music folder…** under **Playback sources**. Native Wayland does not support dropping folders in this version; use the chooser. SpotVisual scans folders and subfolders for FLAC, MP3, Ogg Vorbis and WAV, reads tags, and uses the filename for missing titles. Put `Song.lrc` (or `Song.json`) next to `Song.flac` to load the lyrics. No playlist JSON needed.

`playlist.json` (paths are relative to the playlist file). See `tests/fixtures/playlist.example.json`:

```json
{ "tracks": [
  { "title": "My Song", "artists": ["Me"], "audio": "music/my-song.flac", "lyrics": "lyrics/my-song.lrc" },
  { "id": "stable-id", "title": "Another", "artists": ["X"], "duration_ms": 215000,
    "audio": "music/another.ogg", "lyrics": "lyrics/another.json" }
]}
```

* `audio` is optional (FLAC, MP3, Ogg Vorbis, WAV). Only use audio you are allowed to play.
* Without an `id`, the track identity is a fingerprint of the canonical path and file size.
* The queue wraps around (repeat all). Durations come from the file when they are not given.

### Lyrics formats

**Second line.** Put `Song.second.lrc` beside `Song.lrc` or `Song.json` with your own romanization or translation. Match its timestamps to the primary lines; a line further than one second from its nearest primary line is ignored. In the lyrics override folder, use `<id>.second.lrc` or `Artist - Title.second.lrc` to add a second line to existing lyrics.

**LRC.** Supports `[mm:ss.xx]` with several timestamps per line, metadata tags, `[offset:+ms]` (positive = earlier), Unicode, and blank lines (they mark instrumental gaps). Malformed lines are skipped and counted. Lines with equal timestamps are merged in file order. A line ends where the next one starts, or at the track duration. **Enhanced LRC** word tags (`<mm:ss.xx>word`) give exact word timing.

**Duets.** A label at the start of a line sets its singer: `F:`, `M:` and `D:` (both), `v1:` and `v2:`, or a name that comes back, such as `Ana:`. A label also counts for the lines after it, until the next one, and is not shown. Labels only count when the song marks at least two singers, so an ordinary colon in a line stays.

**Word-level JSON** (`spotvisual-words`, version 1):

```json
{ "format": "spotvisual-words", "version": 1, "offset_ms": 0, "instrumental": false,
  "lines": [ { "start_ms": 1000, "end_ms": 2500, "text": "optional",
               "words": [ { "text": "Neon", "start_ms": 1000, "end_ms": 1500 } ] } ] }
```

A line may have a `"voice"`: 1 for the first singer, 2 for the second and so on; 0 or none means everyone. When a line has no word timings, SpotVisual spreads the words over the line with a syllable/character heuristic. These words are labeled `estimated` (the overlay shows "word timing estimated"). SpotVisual never claims true word sync for them. Instrumental tracks never get invented lyrics. Unsynchronized (plain text) lyrics are rejected.

## Extract lyrics

Open **Extract lyrics** on the home screen. Drop one audio file or click **Choose audio…** (use the chooser on native Wayland). Click **Transcribe locally** for a multilingual draft or **Recover vocals** to run an additional local vocal-separation pass. With these two, audio never leaves your computer. The models can miss or mishear singing, especially when voices overlap or the language changes mid-line.

While transcription runs, the current stage and elapsed time update live. The process log keeps the latest steps so you can see what finished or failed.

In **Review timed lyrics**, use **Listen to line** to compare a draft line with the audio. Edit the start time in seconds and the text, then click **Apply line edit**. Clear the text to remove a wrong line, or choose the next line after a gap and use **Insert before selected line** to add a missing phrase. **Save LRC beside audio** writes `Song.lrc`, or `Song.draft-1.lrc` (and so on) if that name is taken. It never replaces an existing file. Use the exact same audio edit for playback. The result is line-timed, not a verified karaoke track.

Extraction needs FFmpeg and Python with `faster-whisper`; listening in the review panel also needs `ffplay`. Setup on Linux:

```bash
python3 -m venv ~/.local/share/spotvisual/transcribe
PY=~/.local/share/spotvisual/transcribe/bin/python
"$PY" -m pip install faster-whisper
"$PY" -c 'from faster_whisper.utils import download_model; download_model("small")'
```

SpotVisual finds that environment by itself. To use another one, or on macOS and Windows, set `SPOTVISUAL_TRANSCRIBE_PYTHON` to its Python (`bin/python`, or `Scripts\python.exe` on Windows). Download models once before going offline. `SPOTVISUAL_WHISPER_MODEL` can point to a compatible, multilingual CTranslate2 Whisper model directory. For **Recover vocals**, install CPU-compatible PyTorch and `demucs==4.0.1` in the same environment, then cache `htdemucs` with `"$PY" -c 'from demucs.pretrained import get_model; get_model("htdemucs")'`. Recovery needs more time, disk space, and RAM than standard transcription. Both modes accept up to 90 minutes of audio.

**Optional cloud transcription:** With **Use AI (optional)** on, **Transcribe in the cloud** uploads the whole song, in short sections, to the service in **AI settings…**, and uses its words with timing worked out on your computer. It is faster than local transcription but needs internet, and the service's usage limits apply. It works with 9Router when that offers a speech-to-text model (listed at `/v1/models/stt`), and still needs the local setup above. The model ID in the settings is only for spelling suggestions.

**Optional AI spelling suggestions:** Turn on **Use AI (optional)** on the Extract lyrics page and click **AI settings…**. Enter an OpenAI-compatible base URL (for example `http://localhost:20128/v1` for 9Router), the exact model ID listed by your provider and, if it needs one, an API key. The key is stored in the system keyring, or in a private file if `spotify.token_store = "file"`. Without a saved key, `SPOTVISUAL_LYRICS_API_KEY` or `NINEROUTER_KEY` is used. While reviewing, **Send this line to AI** sends the selected draft text and any reference you pasted, not the audio or timestamps. A local router may forward this text to a remote provider. Review the returned change and accept or dismiss it; nothing is sent automatically.

## Video export

Install `ffmpeg` with `libx264` on your `PATH`. Export writes H.264 video and AAC audio to a new MP4; it never overwrites a file. Use audio you have permission to export. Spotify, other players and MilkDrop are not exported.

Select **Demo** or **Local playlist** on the home screen and click **Export video…** to save the first song at 1080×1920 and 30 fps. On Linux, the save dialog requires `zenity`. For another track, size or clip range, use the CLI:

```bash
spotvisual export --playlist ./playlist.json --track 2 --size 1080x1920 --from 12.5 --to 27.5 --out clip.mp4
```

Track numbers start at 1. `--from` and `--to` are seconds, defaulting to the start and end of the song. Both dimensions must be even. Omit `--playlist` to export a built-in demo track offline.

## Architecture

```
crates/
  spotvisual-core      models, playback clock, LRC/JSON lyrics, timeline + validation,
                       procedural planner, pure frame compositor, display topology
  spotvisual-engine    providers (demo/local player, Spotify, MPRIS), scheduler, SQLite cache,
                       audio tap/analyzer, playback watcher
  spotvisual-render    Bevy windows/cameras, entity pools, overlay, controls
  spotvisual-projectm  optional projectM: detection, preset allowlist, FFI, headless EGL visualizer
  spotvisual-app       `spotvisual` CLI, config, wiring
```

The suggested 10-crate split was merged into 5 crates. Bevy compiles slowly, and the merged crates have clear owners: all IO-free logic lives in `core`, all runtime services in `engine`. Dependencies point toward `core`.

Runtime flow:

1. The watcher polls the provider (local: 100 ms; Spotify: 1.5 s while playing, 5 s idle, queue every 12 s and right away on a track change; MPRIS: 200 ms). It sends snapshots to the renderer through a channel.
2. The renderer's `PlaybackClock` estimates the position from monotonic time. It ignores jitter up to 15 ms, smooths errors under 100 ms over 250 ms, re-anchors errors up to 500 ms, and treats 500 ms or more (or a track/device/generation change) as a discontinuity that resets transient visuals. It stops advancing 6 s after the last observation, so a vanished provider never "plays on".
3. The scheduler keeps a window of the current track plus the next 5 distinct tracks, with 2 workers. The current track always has top priority and can preempt the least important running job. Tracks that leave the window are cancelled, unless they are already planning. Finished results are always kept. Each job checks the memory cache, then SQLite, then fetches lyrics (with a timeout), then plans, validates, persists and publishes an `Arc<Timeline>`. Transient errors retry with exponential backoff, jitter and Retry-After. After the retries run out, the job falls back to a title/ambient timeline. "No lyrics" results are cached with a TTL (default 10 min).
4. The renderer looks up the timeline by the **current track key**, so a late result for another track is never shown. If a timeline arrives mid-track, it starts at the current position. Every visual is a pure function of position (`compose`/`compose_canvas`). The render schedule does no IO, network, SQLite or blocking locks.

Cache identity: `track key + lyrics source revision + schema version + planner version + planner config hash`. Changing a lyrics file (size/mtime) or the preset invalidates the cached timeline.

## Motion design

Original effects: punch zoom, word focus, editorial highlight (three-colour spans), grapheme-safe letter focus, repetition wall (bounded tiles), geometry tunnel, motion trails (computed from time, so seeking is deterministic), gradient/invert, karaoke, magazine match cut, typewriter, neon, film credits, handwriting, word pictures, word tunnel, city, comic, cut-out letters, departure board and arcade. Cross-screen effects: drop, rise, slide, seam span, bounce. Title and ambient scenes cover intros, gaps and tracks with no lyrics.

The planner avoids repeating either of the last two effects. It picks effects from line density, repetition, emphasis and duration. Background colour changes at most once every 700 ms and always cross-fades, so the screen never strobes. Palettes keep ≥ 4.5:1 contrast. Reduced motion turns off scale punches, trails, scrolling and travel. Audio features (RMS/onset from the local player's own PCM) only add a small, clamped scale accent and the background pulse described under Styles. SpotVisual makes no beat-sync claims.

The bundled fonts are Inter, Playfair Display (match cut and film credits), Courier Prime (typewriter), Tilt Neon (neon), Caveat (handwritten), Bangers (comic), Bebas Neue (departure board) and Press Start 2P (arcade), and for lyrics Anton, Unbounded, Bowlby One, Abril Fatface, Alfa Slab One, Righteous, Fredoka and Pacifico, all under SIL OFL 1.1. They are embedded in the binary. Characters they lack, such as Japanese, Korean and Chinese, come from the fonts on your system.

## Multi-monitor and the shared canvas

* `single`: one window.
* `independent`: one window per monitor. Each window composes on its own, with its own palette shift and offset, from the same clock.
* `shared-canvas`: one logical typography scene across all monitors. Each output gets a borderless fullscreen window and a camera placed over its own rectangle of a shared world. A word that crosses a seam is clipped by each camera, so it is split across the screens, never shown twice. Both cameras use the same clock sample in each frame.

Coordinates are documented in `crates/spotvisual-core/src/topology.rs`: global layout is in logical px with +y down, the world has +y up with its origin at the canvas centre, and each output converts to physical pixels only at its own viewport. Topology validation rejects overlaps, duplicate IDs and bad sizes, and normalizes negative origins. `bezel_gap` adds virtual space between displays. Routes only run through the shared edge of adjacent displays, never through empty canvas. With one display, or when no route exists, the effects fall back to in-screen variants. The choreography is planned in normalized form, so rearranging monitors never invalidates cached timelines.

### Arranging screens

<img src="docs/media/screens.png" width="620" alt="Displays page: a map of two monitors, a switch for each, and buttons for scale and position">

The *Displays* page of the home screen shows your monitors on a map. Use it when the detected positions or sizes do not match your desk:

* Drag a screen to where it stands. Edges snap together, and a gap stays a gap.
* *Scale* makes the text on a screen larger or smaller next to the others, for example when one has much smaller pixels.
* *Move* shifts it by 10 px for fine tuning, and the switch next to its name leaves a screen out.
* *Use detected layout* goes back to what the desktop reports.

The arrangement is saved by monitor name and takes precedence over `[[shared_canvas.displays]]`.

**GNOME/Wayland notes.** Windows request `BorderlessFullscreen` on an explicit monitor, and SpotVisual never relies on `set_outer_position`. The first window is pinned to its monitor too: Wayland reports no primary monitor, and two fullscreen windows on one output would hide one of them and stall vsync. On the test machine GNOME reported the real arrangement (HDMI-1 at 0,0, eDP-1 at 290,1080), and words crossed the physical seam correctly. Other compositors may not report true monitor positions. If the detected layout is wrong, arrange the screens on the home screen, or set it by hand:

```toml
[visualizer]
layout = "shared-canvas"
[shared_canvas]
bezel_gap = 0.0
[[shared_canvas.displays]]
id = "external"
bounds = { x = 0.0, y = 0.0, w = 2560.0, h = 1080.0 }
[[shared_canvas.displays]]
id = "internal"
bounds = { x = 320.0, y = 1080.0, w = 1920.0, h = 1200.0 }
[[displays]]
monitor = 0   # window 1 -> monitor index 0 (external)
[[displays]]
monitor = 1
```

Press Tab to see each window's display number and its assigned bounds. Calibrate by checking that a dropping word lines up at the seam. `--simulate-stacked --windowed` lets you test the stacked layout on one screen with two windows. If native Wayland fullscreen targeting fails, try XWayland with `WAYLAND_DISPLAY= spotvisual …`. When a monitor is unplugged, its window drops back to windowed mode and the topology is rebuilt. Playback continues.

Consumer 60 Hz displays are not frame-locked. Two windows may present one or more frames apart. SpotVisual does not claim perfect genlock.

## Spotify (official metadata only)

1. Create an app at <https://developer.spotify.com/dashboard> (you do this yourself). Check the access tier, Premium requirements, allowed users and enabled endpoints.
2. Register the redirect URI `http://127.0.0.1:8888/callback` (an IP address, not `localhost`).
3. `export SPOTIFY_CLIENT_ID=<your client id>`. This is a public client ID; no client secret is used.
4. `spotvisual auth spotify` opens the browser for the PKCE (S256) flow, with scopes `user-read-playback-state` and `user-modify-playback-state`; the second is used only when you press a playback key or the sleep timer ends. The refresh token goes to the system keyring. If no keyring is available, set `spotify.token_store = "file"` to opt in to a 0600 file. Tokens, the verifier and the callback code are never logged.
5. `spotvisual auth status`, `spotvisual inspect --provider spotify`, `spotvisual auth logout`.

### Spotify policy

Spotify's developer policy restricts synchronizing Spotify recordings with visual media and combining Spotify with third-party lyrics. Premium or developer access does not grant those rights. So `run --provider spotify` follows playback metadata and shows **title/ambient visuals only**. Synchronized lyrics stay off unless you set `spotify.synchronized_visuals_authorized = true` after you verify you have the rights and approval. If you set it, SpotVisual fetches synced lyrics for the current and upcoming tracks from [LRCLIB](https://lrclib.net), a community database, by title, first artist, album and duration. It falls back to a title/artist search when the exact lookup fails. When an upload has word-level timing, SpotVisual uses it so each word lands when it is sung, and prefers such an upload over a line-only match. Otherwise it spreads each line's words with a syllable estimate. LRCLIB lyrics are third-party and copyrighted. SpotVisual keeps them in memory only and never writes them to the cache. Tracks without synced lyrics show title/ambient visuals. Setting the flag is your statement that you have the rights to do this; SpotVisual cannot check it. Spotify reports only a playback position, so lyrics can trail the audio by a steady amount (more with Bluetooth). Tune it live with ←/→ (Shift for 100 ms steps), then set it with **Lyrics timing** (±50 ms) under *Advanced settings* on the home screen, which saves it with your other home-screen choices. Without the home screen, use `spotify.offset_ms` in `config.toml`; a value set on the home screen takes precedence. The offset applies to Spotify sessions only. Tuning it with ←/→ also saves it for the current playback device (`device-offsets.toml` in the config folder), and SpotVisual restores it whenever that device plays again; the home-screen value is the starting point for new devices.

At the start of each track a short notice says whether its lyrics are word-synced, line-synced (word timing estimated) or missing. If the lyrics are wrong or out of sync, press **L** to switch to the next LRCLIB upload for that track; the choice is remembered. To use your own lyrics for a track, put a file in the lyrics folder (`~/.config/spotvisual/lyrics/`, shown by `spotvisual doctor`) named `Artist - Title.lrc` (first artist, as Spotify shows it) or `<Spotify track ID>.lrc`. `.json` in the word-level format also works. Your file replaces LRCLIB for that track. SpotVisual never uses unofficial endpoints, scrapes, or captures Spotify audio. The supported path for synchronized visuals is local media with your own or licensed lyrics.

## Other media players (MPRIS)

*Other players* on the home screen, or `run --provider mpris`, follows whatever plays on this computer through MPRIS, the Linux desktop's standard media interface: VLC, mpv (with its MPRIS plugin), browsers and most music players. It needs no login. A music player wins over a browser tab when both play.

* **Lyrics** come from your lyrics folder first, then from LRCLIB. For that, the title, artist, album and length of each song are sent to lrclib.net. Only items with an artist and at most 15 minutes long are looked up, but a short browser video can match too. Set `online_lyrics = false` under `[mpris]` to look up nothing.
* **YouTube Music and YouTube** work in any browser that reports what it plays, such as Chrome: start the song there, choose *Other players* here. Songs from an album match best. A music video is often longer than the song, so SpotVisual also accepts lyrics of the same song and artist with another length, the closest first. If the video has an intro, press **A** when the first line is sung; this is remembered for that video. A break in the middle of a video cannot be corrected this way, and an advertisement can confuse the timing until the song goes on.
* **Spotify tracks** that arrive this way follow the same [policy](#spotify-policy) as Spotify mode: no lyrics unless `synchronized_visuals_authorized` is set.
* MPRIS does not say what plays next, so lyrics load when a song starts. It gives no audio either.
* The lyrics offset (←/→) is remembered per player.

## projectM (milkdrop/hybrid)

Ubuntu 24.04 only packages projectM 3, which has a different C++ API. Build projectM 4 into a user prefix. This needs no root and changes nothing system-wide:

```bash
git clone --depth 1 --branch v4.1.8 --recurse-submodules https://github.com/projectM-visualizer/projectm.git
cmake -S projectm -B projectm/build -G Ninja -DCMAKE_BUILD_TYPE=Release \
  -DENABLE_SYSTEM_PROJECTM_EVAL=OFF -DCMAKE_INSTALL_PREFIX=$HOME/.local/opt/projectm-4
ninja -C projectm/build install
export PKG_CONFIG_PATH=$HOME/.local/opt/projectm-4/lib/pkgconfig   # e.g. in ~/.profile
cargo run --release --features projectm --bin spotvisual -- demo --mode hybrid
```

To uninstall, delete `~/.local/opt/projectm-4`. `spotvisual doctor` shows which library it found. It looks in the pkg-config libdir first, then the dynamic loader path (`ldconfig`, `LD_LIBRARY_PATH`).

How it works:

* libprojectM is loaded at runtime with `libloading`, so a build with the feature still starts without the library. A missing library gives a clean fallback.
* projectM runs on its own thread in a headless EGL context: Mesa's surfaceless platform with OpenGL 3.3 core and an off-screen pbuffer. It needs no window system, so it works on Wayland, X11 and headless.
* Each frame is read back with `glReadPixels` into a single-slot mailbox (newest frame wins). Bevy uploads it as a texture behind the lyrics. This CPU readback is the bounded GL→wgpu bridge. It holds at most one frame in memory and needs no GL/Vulkan interop.
* `milkdrop` mode shows the visualizer alone. `hybrid` mode draws native-resolution lyrics on top, with the visualizer at `background_opacity`.
* Local and demo audio reaches projectM through the same bounded PCM tap the FFT uses. Spotify and other players give no PCM, so presets still animate but react to the music only with [Move with the music](#beat) on.
* The visualizer is cover-fitted to each display without stretching. The same image is shown on every display; there is no projectM spanning across the shared canvas.

Settings, all in `[projectm]`:

* `background_fps` sets the visualizer frame rate.
* `render_scale` sets the internal size as a fraction of the largest window. `max_internal_width` and `max_internal_height` cap it.
* `background_opacity` sets the visualizer's alpha in hybrid mode.
* `preset_dirs` lists allowlisted preset directories. Only `.milk` files of 256 KiB or less inside these directories are loaded.
* Presets rotate every 30 s. With no `preset_dirs` configured, three bundled original presets are used (`assets/presets`, same license as SpotVisual).
* `enabled` is informational. `--mode milkdrop|hybrid` or `visualizer.mode` starts projectM.

libprojectM is LGPL. It is linked dynamically; include its notices if you distribute it. Third-party presets carry their own licenses.

## Performance

Targets for a Ryzen 7 250 / Radeon 780M at 60 Hz: 60 FPS lyrics, cached handoff within 100 ms of a track change, planning under 100 ms. The Tab overlay shows frame p50/p95. `spotvisual bench` measures planning. The text is rasterized at native resolution and pools are bounded (112 text and 48 rect entities per pool, ≤ 12 timelines kept in the renderer, 32 in scheduler memory, 16k-sample audio ring). Use `vulkaninfo --summary` (it should show RADV, not llvmpipe), `free -h`, `vmstat 1`, `wpctl status` and optionally `amdgpu_top`.

Measured on 2026-12-21 (Radeon 780M, RADV/Vulkan, GNOME Wayland, release build, `--windowed --mute`, 20 s runs with `SPOTVISUAL_EXIT_AFTER_SECS=20`). Peak RSS comes from `/usr/bin/time -f %M`:

| Run | Frames | p50 | p95 | p99 | >20 ms | Peak RSS |
|-----|--------|-----|-----|-----|--------|----------|
| `demo` (one window) | 1489 | 13.3 ms | 14.4 ms | 14.7 ms | 10 | 210 MiB |
| `demo --layout shared-canvas --simulate-stacked` (two windows) | 1485 | 13.4 ms | 14.1 ms | 14.8 ms | 12 | 207 MiB |
| `bench --iterations 20` (planning) | — | 0.050 ms | 0.064 ms | — | — | — |

The p50 of about 13.3 ms matches the display refresh rate. The frames over 20 ms come at startup, while shaders and fonts warm up.

Fullscreen on the real stacked pair (both outputs at 60 Hz, `--mute --layout shared-canvas`, 8–10 s runs, release build):

| Mode | Frames | p50 | p95 | p99 | >20 ms | Peak RSS |
|------|--------|-----|-----|-----|--------|----------|
| `lyrics` | 473 | 16.7 ms | 17.2 ms | 31.9 ms | 7 | — |
| `hybrid` (projectM 1280×720 at 30 FPS, `--features projectm`) | 595 | 16.7 ms | 17.1 ms | 28.8 ms | 8 | 286 MiB, 37 % of one core |
| `milkdrop` | 530 | 16.7 ms | 17.7 ms | 30.3 ms | 19 | — |

## Testing

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --release --bin spotvisual
cargo test -p spotvisual-projectm --features projectm   # renders real frames when libprojectM 4 is found, skips otherwise
```

The tests use only original fixtures (`tests/fixtures/`) and mock HTTP. They never need live credentials. Headless tests check the cross-monitor math, but not physical monitor behaviour.

Diagnostics for screenshots and recordings: `SPOTVISUAL_SCREENSHOT_DIR=<dir>` saves a PNG of every window every 2 s (`SPOTVISUAL_SCREENSHOT_EVERY_MS=100` for animation frames), and `SPOTVISUAL_EXIT_AFTER_SECS=<n>` exits after `n` seconds and logs frame timings. The README media were made this way from `spotvisual demo --mute`.

## Troubleshooting

* **Black window or llvmpipe:** run `spotvisual doctor` and make sure `mesa-vulkan-drivers` is installed. `WGPU_BACKEND=gl` forces OpenGL.
* **No audio:** use `--mute` to run on the internal clock. Check `wpctl status`.
* **Boxes instead of Japanese, Korean or Chinese text:** install a font for them, for example `sudo apt install fonts-noto-cjk`.
* **Shared canvas misaligned:** arrange the screens on the home screen, or set `[[shared_canvas.displays]]` bounds and `[[displays]] monitor` by hand (see above).
* **Corrupt cache:** it is moved aside automatically (`timelines.corrupt-<time>`). `spotvisual cache clear --yes` empties it.
* **Logs:** `SPOTVISUAL_LOG=debug`. Logs never contain tokens or full lyrics.
* **Lyrics timing reports:** set `[diagnostics] session_log = true`. SpotVisual then appends one JSON object per line to `session-log.jsonl` (path in `spotvisual doctor`): the lyric timing source of each track, how far Spotify's reported position drifted between polls, offset changes, lyric failures and provider errors. It logs track IDs, not titles, and nothing leaves your machine. Attach it to a bug report after reading it.

## Licenses

Code: MIT ([LICENSE-MIT](LICENSE-MIT)) OR Apache-2.0 ([LICENSE-APACHE](LICENSE-APACHE)), at your option. Fonts: SIL OFL 1.1 (`assets/fonts/OFL*.txt`). Icons: [Lucide](https://lucide.dev), ISC and MIT (`assets/fonts/LICENSE-Lucide.txt`). The Spotify logo comes from Simple Icons (CC0) and is a trademark of Spotify AB; it only marks the Spotify source. The SpotVisual logo and the pictures in `assets/ui` were made for this project. Every lyric fixture and the demo audio are original works made for this project.

## Contributing

Contributions are welcome. Read [CONTRIBUTING.md](CONTRIBUTING.md) first, and follow the [Code of Conduct](CODE_OF_CONDUCT.md). Report security problems privately as described in [SECURITY.md](SECURITY.md).
