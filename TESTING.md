# Linux verification

Run commands from the checkout. The scripts use disposable stores and generated media. They never require a Stremio account. Guest catalog views can request public metadata and art. Keep real credentials and configured manifest links out of test fixtures and screenshots.

## Build and headless tests

```sh
tests/check
```

The default command runs `rust` and `app`. The Rust group uses Python 3 for an isolated process-group test. It checks formatting and Clippy, tests the workspace, builds documentation and builds the debug client. The app group uses Python 3, FFmpeg with libx264, OpenSSL and Rune's headless renderer. The tests interact with the application through its input and accessibility APIs and run the native player with null audio.

The playback tests serve generated HLS and DASH video over loopback. They check headers, paused starts, seek and shutdown during a delayed DASH segment. An extensionless DASH manifest requires two requests. A direct `.mpd` manifest, an HLS playlist and an HTTP 404 each require one. Two M3U tests resume both forms of DASH while paused. A mixed playlist checks that a retry resumes the first video, starts the next one from the beginning and reloads that second entry in place. Another test holds a DASH segment open until playback has resumed past it after a manual reload. Two tests seek between frames while the server holds a segment. One changes the target before the server replies. Each completed seek must match a frame timestamp after the server releases the segment. The desktop tests reload a paused video and check add-on and local subtitle selection. Two tests return HTTP 404 on manual reload. They retry the failed entry in a single-video playlist and in a two-video playlist, retaining pause and mute. The second video must start only after the first plays through. The X11 test delays a reload across a forward seek, reads the decoded frame and checks the saved offset and watched count. It also interrupts a running child after a periodic save and confirms the new process resumes at that position. The torrent fixture stops an external service during playback and checks that reloading through the bundled service keeps the paused position. Two network tests interrupt an open with Stop or a new selection. A unit test delivers the earlier format error after each action and checks that the player ignores it.

The interrupted playback tests fail range requests after the video has opened. mpv reports the resulting loss of data as the end of the file. The tests check that a failed resume, a failed seek and lost HLS segments are errors, that no snapshot reports the end or a position near it, and that a reload continues in place. An earlier failure must not hide the real end. The same applies to an entry of a remote playlist, which must not start the next one, and to a broadcast that is cut off. One test delays the event thread so that mpv's events arrive together. The relay tests check which failures are repeated, that each attempt sends the same request, that a silent server gets another request without losing the first one, that a redirect does not reveal the add-on's link, and that a playlist behind a cookie plays from its own server. The Real-Debrid tests use local servers that are slow, silent, broken or stop halfway. They check that the fastest one plays, that a failed one is avoided, that a new link is requested once, that private headers stay with the add-on, and that a reply for another position or file size is refused. The server in the link must play if all others refuse. A comparison that the user abandons must not leave a ranking without a working server. One test lets a server stop or break off in the middle of a film and checks that mpv receives the rest from the next server. The opening tests check that the end and the start of a film come from memory with the right data, that a wrong size from the add-on or a missing end does no harm, that a start that mpv left is dropped after a moment, and that mpv opens a generated film in the middle without another request for its index. These films do not make mpv return to the start. A separate test does that without mpv. No test contacts Real-Debrid. The desktop tests lose the second half of an episode and check that the next one does not start. They also resume an episode from Board and check its name and the download speed in the player.

The transport stream test plays the same video from a nonseekable HTTP response and a seekable file. Only the file has a fixed duration. The account fixture covers delayed duration, episode changes, a seek before the first ordinary timestamp, stopping before the duration arrives, explicit Next and end of playback.

The Stremio API fixture checks email login, rejected credentials, registration, Stremio-hosted Facebook and Apple sign-in, browser and QR linking, signing in again during logout, profile PINs, library and configured add-on sync, failed uploads and pulls, recovery, an edit during a delayed focus refresh, email and provider import, locked destinations, consent, the supporter tour and logout. It also checks a failed refresh with a confirmed install, two edits queued during a failed save, an all-profile removal that supersedes a failed install, a newer or protected server copy, a delayed reply after a PIN unlock, and logout with pending edits on another profile. It plays 40% of an episode, seeks to 80%, receives a catalog response, changes another title and advances manually. It checks that the episode stays unwatched and that only 40% counts as viewed. One case clears the active movie’s offset and checks that the next second of playback adds one second to the watched time. Two more cases change the library between load and the first frame, then move the saved position ahead of the player. Both verify the decoder position and watched time. Local add-on and media servers exercise install, upgrade, permission prompts, stream selection, subtitles, seek, resume, manual episode search, metadata failure, episode selection and autoplay. The headless tests check a 720 × 480 window, mute on queue changes and a single Cast connection for manual and automatic advancement. The stream picker cases use episodes with different binge groups and check that mute and the Cast session survive an extra selection. The Cast fixture emulates a receiver on loopback. It cannot establish interoperability with a physical device.

The layout test checks sign-in and registration, account and navigation menus, add-on and Discover controls, compact filters, the Downloads prompt at 720 × 480 and subtitle preview bounds against the pinned Web reference. It also checks that opening consent links leaves the checkboxes unchanged. The settings test covers German labels at 175% zoom, compact navigation, desktop preferences, video renderer selection, the Vulkan fallback and Discord consent. The headless tests never publish Discord activity. A separate test exercises the protocol with a local socket pair.

Use `APP=target/release/stremio-rune tests/check app` to test the release client. Set `PYTHON` to a Python executable with the required modules when using a virtual environment.

## Desktop tests

| Command | Requires | Checks |
| --- | --- | --- |
| `tests/check x11` | Xvfb, python-xlib, FFmpeg, D-Bus, gdbus, playerctl | Native window, media pixels, single-instance handoff, minimize, recovery, MPRIS controls, direct quit, resume after restart, end-of-file progress and temporary guest cleanup |
| `tests/check wayland` | Sway, wtype, grim, FFmpeg, dbus-run-session | Window, input, playback and seek in a private compositor |
| `tests/check tray` | Sway, wtype, grim, D-Bus, python-dbus, PyGObject | Zoom and close behavior with a simulated tray host, tray activation, host loss and the fallback dialog |
| `tests/check gpu` | Hardware EGL, OpenGL 4.2, GBM, Vulkan DMA-BUF and FFmpeg with libx265 | Frame orientation, paused resize, subtitles, buffer reuse, busy and rejected imports, no EGL driver, HDR10 and HLG on SDR, and FP16 output in Rune |
| `tests/check hdr` | libmpv, FFmpeg with libx265, zscale, tonemap and libplacebo, a Vulkan driver | Software output with Vulkan, forced loss of Vulkan and CPU-only conversion. Each checks actual HDR10 and HLG pixels and the following SDR clip |
| `tests/check keyring` | GNOME Keyring, D-Bus, busctl | Signed-in profile save, process restart and logout with an isolated Secret Service |

The GPU test renders generated HEVC clips into Rune's Vulkan surface shader. It reads values from a floating-point texture at a simulated 420 nit peak. The test pattern includes a strip below nominal black to catch invalid floating-point values in dark areas. It replaces the Vulkan device with the player paused and verifies that the picture is unchanged. It also changes the window format on the same device and holds back an old frame during a device switch to verify the renderer rejects it. A second check holds all four shared buffers, seeks from a dim frame to a bright frame while paused and verifies both pictures as the renderer recovers. The tests also check SDR fallback after losing the HDR window. This measures the compositor input. It cannot verify a physical panel's brightness, driver output or desktop HDR setup. The paused playback test also changes the desktop peak from SDR to 417 nits, 600 nits, SDR, and 420 nits. It checks the video samples and the playback position after each change.

To test live changes, start Rune on an SDR Wayland desktop. Play a PQ clip with **Automatic (GPU)**. Press **Shift+I**. Enable HDR on every active display while the clip plays. Check that **Output** changes to **HDR · scRGB** with the desktop peak. Pause the clip and switch back to SDR. Check that **Output** changes to **SDR** and the position stays fixed. The command `cargo test --locked --bin stremio-rune active_wayland_hdr -- --ignored --nocapture` reports the peak when all active displays report HDR.

Use `tests/check keyring` for the isolated storage tests. The wrapper creates a separate bus, control socket, keyring, home directory and fake account. The 27 process checks cover losing an upload reply, a concurrent edit on another device, closing during a read or a write, and an administrator changing a single profile or all profiles before a restart. The suite verifies that the next launch retries a failed watched-status update for the correct account. It also exits with a paused seek saved only on disk. On restart the simulated account must receive one update with 80 seconds of progress, 16 seconds watched and a watched count of zero. An add-on edit still requires an explicit save on the current profile. The test also disconnects the keyring during logout, reconnects, and verifies deletion after a restart.

## Account sync and optional live checks

`cargo test --locked --bin stremio-rune email_and_link` exercises the native UI and the pinned Stremio Core with synthetic HTTP replies. The test delays requests across PIN unlock, profile switches, Trakt setup, account import and focus changes. It checks which profile receives each upload, rejects incomplete lists, simulates failed saves and failed recovery reads, and checks updates to watch progress. It delivers a library reply from before a PIN unlock after the same profile has signed in with the same key. The fixture also exercises two successive installs, removal while an upgrade is reading or saving, a newer copy from another device, and recovery of a removal from an older build. Administrator tests cover both reply orders, switches to profiles without drafts, returning to the main profile during a write, explicit rejections and missing API replies. They check the final list sent by Resolve. The Rust group also runs a separate process to test the read-only login flow and verify the allowed requests and empty account store.

`APP=target/release/stremio-rune tests/check public` needs Internet access. It opens isolated guest sessions, checks public catalogs, a Cinemeta manifest, search and series data, and plays a public W3C-hosted video with null audio. Network delays and changes in catalog data can affect these checks. This group runs only when selected.

Run `tests/check streams` to test public MP4, HLS and DASH playback through the native engine with null audio. This group also plays 4K AV1, the HDR10 picture of an HDR10+ rendition, and Dolby Vision Profile 5 from [Apple's HLS examples](https://developer.apple.com/streaming/examples/). It needs Internet access, hardware OpenGL and FFmpeg with libplacebo and Vulkan. These checks can transfer hundreds of megabytes. Each test starts a stream, pauses, seeks, resumes and closes it. The DASH test also requires the audio and video clocks to agree within 250 ms after resume. The Dolby Vision check verifies a BT.2020 PQ output from the filter. The Apple renditions are video only. No clip is included in the package.

For a manual live check, run `./target/release/stremio-rune --verify-account` in a desktop session. Approve the short-lived link yourself in a browser or on a second device. Keep the QR code and link private. The result window reports success only after the library loads and a second read confirms the user ID and ordered add-on URLs. The check uses temporary storage, disables redirects and blocks outgoing requests outside link sign-in and the account, library and add-on reads. It requests no manifest or stream from your providers. Closing the window does not revoke the server session. The ordinary `--temporary` flag uses temporary storage but permits account writes.

## Stremio Service

Use a free loopback port 11470 or put the tests in their own network namespace as shown below. These checks need FFmpeg, ffprobe, ps, curl and the prepared runtime. Preparation verifies the downloaded script and Node.js against their pinned digests. The Rust integration test uses the debug copy even when the UI test uses the release client.

```sh
tools/prepare-runtime target/debug
CARGO_NET_OFFLINE=true unshare --user --map-root-user --net -- bash -c 'ip link set lo up && tests/check service'
tests/check torrent
```

The service checks read generated torrent metadata, load settings, simulate an independent server going offline and test recovery and managed downloads from a local HTTP fixture. They exercise subtitle synchronization with a simulated subscription and stop the service that they start.

The separate `torrent` test uses `/usr/bin/python3` with libtorrent bindings. It requires Linux user and network namespaces, util-linux and iproute2. It refuses to serve traffic outside a loopback-only namespace. The test generates H.264 media with FFmpeg, starts a private seeder and tracker, installs a local add-on that returns an `infoHash` stream, and checks startup and playback without opening Settings. At 720 × 480 it opens playback information and streaming statistics in both orders and checks that only the requested panel stays visible. It also uses an account fixture with downloads enabled, requests a torrent download with the service stopped, opens Downloads immediately and compares the completed file to the seed. It does not contact a public torrent swarm.

The `all` group includes the ordinary service, desktop and Rust suites. Run `tests/check torrent tray gpu hdr streams` and the visual comparisons separately. For a release build, stage the companion with `tools/prepare-runtime target/release` before setting `APP=target/release/stremio-rune`.

## Linux archive

```sh
tools/package
tests/package.sh target/dist/stremio-rune-0.1.0-cachyos-x86_64.tar.gz
```

Packaging requires Python 3, curl, GNU tar, xz, gzip and sha256sum. The package build uses a separate target directory and sets the Rust target CPU to `x86-64`. System libraries still need to support the host processor. The smoke test needs desktop-file-utils, readelf, user and network namespaces, FFmpeg, ps and iproute2. It checks the archive and runtime digests, runs the installer with spaces in the home and data paths, validates the launcher, opens Player settings using a deep link and starts the companion with the system Node.js excluded from PATH.

## Visual comparison

Use a local copy of the pinned Stremio Web build with `index.html` and its static assets at the root of a reference directory. Put publicly accessible response bodies in `fixture/<host>/<URL path>` below that directory. The sample used for this build includes Cinemeta’s movie and series catalogs, the series metadata for `tt0903747` and its artwork. Neither test client uses a real user's profile. Keep the reference copy and fixtures out of the archive.

The capture script uses Python Playwright with Chromium in an offline context, intercepts requests from local files, dismisses the guest server notice and saves screenshots with element bounds. Supply `--chromium PATH` if the local executable is outside Playwright's default path. Native capture uses the same data through a test-only Rust adapter. Build and fetch the locked dependencies before disconnecting the network.

```sh
reference=target/qa/comparison-web
sizes=1440x900,960x630,1280x720,1920x1080,720x480
python3 tools/capture-layout.py "$reference" --sizes "$sizes"
CARGO_NET_OFFLINE=true unshare --user --map-root-user --net -- bash -c \
    'ip link set lo up && python3 tools/compare-layout.py "$1" --sizes "$2" --complete' _ "$reference" "$sizes"
```

FFmpeg compares the full unscaled windows in RGB at scale 1. The script records mean absolute channel error from 0 to 255, structural similarity (SSIM), the percentage of exactly identical pixels and the percentage with all three channel differences at most five. Use `--native DIRECTORY` to examine existing captures. The resulting `target/comparison/metrics.json` is evidence for those views only. Text shaping, small window layouts, device settings, add-on responses and real player rendering can differ. A high SSIM score does not certify pixel identity.

## Reference assets

The source revisions are listed in [THIRD_PARTY.md](THIRD_PARTY.md). To regenerate language files from the pinned Stremio Web and Translations source directories, run `python3 tools/translations.py /path/to/stremio-web /path/to/stremio-translations`. The application uses bundled strings at runtime.
