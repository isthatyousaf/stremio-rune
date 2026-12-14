# Stremio Rune

Stremio Rune is an independent Linux desktop client. [Rune](https://github.com/anomalyco/rune) draws the interface, [Stremio Core](https://github.com/Stremio/stremio-core) handles account sync and add-ons, and libmpv plays video inside the window. The desktop layout follows [Stremio Web 6.2.0](https://github.com/Stremio/stremio-web/tree/a3ce992e32a6317be6e6cfb4269fe4dc108016b6). The app uses the Rune revision and renderer patches from [OpenCode Rune](https://github.com/anomalyco/opencode-rune).

## Run on CachyOS

Start the binary in the extracted archive with `./stremio-rune`. From a built checkout, run `./target/release/stremio-rune`. The app opens the Board as a guest on first launch. It supports Wayland and X11.

The x86-64 archive includes Stremio Service and Node.js. Keep the `stremio-service` folder next to the executable. The app uses the host graphics driver, libmpv, libgbm, libudev and AWS-LC. The service also needs `ffmpeg`, `ffprobe` and `ps` from the `ffmpeg` and `procps-ng` packages. On the test machine, `mpv`, `mesa`, `libglvnd`, `systemd-libs` and `libcrypto-awslc` provide these libraries and EGL. Check for missing libraries with `ldd ./stremio-rune`. Use an unlocked Linux Secret Service provider, such as GNOME Keyring or KDE Wallet with Secret Service enabled, to retain a login across launches.

For a desktop launcher, run `./install.sh` **from the extracted archive**. This optional step copies the executable to `~/.local/bin/stremio-rune`, the launcher to `$XDG_DATA_HOME/applications/org.stremio.Rune.desktop`, the icon to `$XDG_DATA_HOME/icons/hicolor/512x512/apps/org.stremio.Rune.png` and the companion files to `~/.local/lib/stremio-rune/stremio-service/`. It advertises supported file types and Stremio and magnet links without changing your preferred handlers. The default value of `$XDG_DATA_HOME` is `~/.local/share`.

To uninstall, log out to clear the saved session, then quit. Remove those three files and the installed `stremio-service` folder. Removing the launcher leaves your local data and downloaded videos in place. Running the binary directly requires no installation.

## Use your Stremio account

1. Open the avatar menu in the top right and select **Log in / Sign up**. Enter your Stremio email and password or register with email. **Continue with Facebook** and **Continue with Apple** open Stremio's sign-in flow in your browser. Leave the Rune sign-in screen open while you finish.
2. To link an existing browser session or use a second device, open the avatar menu as a guest, select **⋮** next to the account name, then select **Continue in browser** or **Log in with a QR code**. Both use a short-lived Stremio link.
3. Select your profile if asked. Open **Addons** in the left sidebar and choose **Installed** to verify your configured add-ons.
4. Rune waits for the profile’s add-ons after a PIN unlock, profile switch or account import. If the list fails to load, select **Retry** in Addons. Returning to the window refreshes your account, add-ons, library and notifications. Rune combines rapid focus changes into one refresh.
5. If an upload fails or you quit before it finishes, open **Addons → Resolve**. If the last refresh failed, select **Retry** first. Retry only reads the list. **Save changes to this profile** reads the latest list again and saves the edits that still apply. **Discard local edits** restores the server list. Both choices affect only the current profile. Check the other profiles separately after an interrupted change to all profiles.

Rune records confirmed edits in order in the account’s keyring entry, grouped by profile. When you return to a profile, Rune checks which edits the server already has. If you switch profiles during an administrator’s change, Rune waits for that request to finish and reads the list again, even if the new profile has no pending edits. A server rejection keeps the earlier local edit. If the reply never arrives, Rune checks the server and follows the administrator’s requested change when the list already matches it. This also applies after a restart. A newer, changed or protected copy on the server takes priority over a pending edit with a saved version. Review that add-on again if you still want to change it. Rune asks before sending any remaining edits. Logging out discards pending edits for all profiles on this device after a warning. Changes already sent to Stremio can still take effect.

Early test builds recorded only the URL for pending removals. When restoring one of those removals, Rune uses the first unprotected copy it reads as the version to remove. That copy may have changed since the original click. If you are unsure, select **Discard local edits** and review the installed add-on before removing it again.

For single-profile edits, the Stremio API replaces the entire add-on list. Rune reads the current list before saving. The two requests are separate, so simultaneous edits from another device can still conflict. Wait for one device to finish before editing on another.

To check a login without keeping the session, run `./stremio-rune --verify-account` from the extracted archive. Authorize the link on Stremio’s website. Rune checks the profile, library and the order of configured add-on URLs across two reads. It discards the local session when the check finishes. This mode creates a real login session but sends no account edits and does not contact the configured add-ons. Use the normal app to sign in for daily use.

Eligible primary accounts can use **Settings → Manage profiles** to manage another profile’s add-ons and catalog order. **Import account** copies a second account’s library and configured add-ons into a new or unlocked profile. Check the destination and confirm before signing into the source account with email, Facebook or Apple.

Installing or removing add-ons, changing account settings, and editing your library or playback history while signed in can change the same account on other devices. Profiles and some settings and downloads depend on account features and profile permissions.

Use **Search or paste link** for titles, Stremio links, manifest URLs, IMDb, YouTube and TVDB links, video URLs or magnets. TVDB links search for the title or numeric ID through your installed providers. Some providers only accept titles. For a new add-on, use **Addons → Add addon** or paste its manifest URL in Search. Review the manifest, permissions and configuration before installation. An add-on with access to watch activity needs an explicit trust selection. **Share** copies the complete configured link, which can grant access to the associated service.

## Playback and streaming

- Browse Board, Discover, Library and Calendar. In Discover, select a title for a preview. Select it again or use **Show** for details and streams. If series metadata omits an episode, enter the season and episode and select **Show Streams**. Availability, artwork, live guides, subtitles and search results depend on the installed add-ons.
- In **Settings**, choose Spotlight catalogs and use content filters to include or exclude tags if your profile allows it. Cinemeta configuration opens its official website, where you can sign in separately.
- Open local videos with **Ctrl+O**, drag them onto the window, or pass paths as command-line arguments. Selecting several videos starts a queue in selection order. Include matching subtitle files such as `Episode.en.srt` or drop a subtitle during playback. The client does not search adjacent files.
- Rune asks Stremio Service to play YouTube videos and trailers. If the service cannot resolve a video, select **Open on YouTube** on the playback error screen. This opens the watch page in your default browser. When no service is available, Rune can open the browser directly.
- Press **Space** to toggle playback or hold it for 2× speed. Use **Left** and **Right** to seek, **Up** and **Down** for volume, **S** for subtitles, **A** for audio, **R** for speed, and **I** for the queue or episode panel. Use **Shift+N** for the next video and **Shift+P** for the previous local file. Linux media controls use MPRIS.
- If a network seek stalls, wait four seconds and select **Reload stream**. You can also press **F5** or **Ctrl+R** in the player. For an active video with a known duration, Rune reopens the current playlist entry at the requested time and keeps pause and mute. If the reload fails, **Retry** reopens the same entry. The source must still be available and support seeking.
- Use **Ctrl+K** for Search, **Ctrl+R** to refresh, **F11** for fullscreen, **Ctrl+/** for shortcuts and **Ctrl+Q** to quit. Enable controller input in Settings. **Ctrl+G** shows the mapping.
- Select **Cast** in the player to discover receivers or enter a receiver address. The same receiver handles queue changes and automatic playback. If you need to choose a stream for the next episode, Rune pauses the receiver and keeps the connection and mute setting while you choose. Only cast on a trusted local network. The receiver connection uses TLS but does not authenticate the device against Google's device certificates. Direct media must be reachable by the receiver. The client can relay selected local files and compatible streams while it stays open. Receiver codec and WebVTT support vary.
- Local files and ordinary HTTP streams play directly. With the default server address, the packaged client starts its companion when a torrent, magnet, download or other stream needs it. You can download a torrent before playing it. If a local server exits, the client checks again on the next request. It first checks for an existing service on `127.0.0.1:11470`. It verifies the bundled server and Node.js against pinned SHA-256 digests and stops its own service when you quit. Use **Settings → Streaming** to choose another server or enable **Start service with Stremio Rune**. Starting a torrent connects to peers and can exchange data in both directions.
- On accounts with the downloads feature, use **Downloads** from the avatar menu. The client's own server provides managed downloads. Direct HTTP transfers use the XDG Downloads folder under `Stremio` when the service is unavailable or the stream needs private request headers. A direct transfer resumes when the final URL and strong entity tag still match. Otherwise it starts over. A changed total size during resume restarts the transfer. Receiving more bytes than expected stops it. After five retries without at least 1 MiB of new, verified progress, use **Retry** to try again. A paused transfer that required headers needs a fresh **Download** action on the same source after a restart. Playlist streams cannot be saved by the direct downloader.

## Video and HDR

**Automatic (GPU)** is the default under **Settings → Playback and app → Video renderer**. Keep **Hardware decoding** enabled for NVDEC on supported NVIDIA systems. Decoding and rendering are separate. The player can still scale and tone map on the GPU when a codec needs CPU decoding. Renderer changes take effect on the next video.

Press **Shift+I** during playback or select **Playback information** in the player menu. Check the decoder, GPU, renderer, source format, output, frame counts and audio sync. **OpenGL → Vulkan · DMA-BUF** means the player shares the final video image with Rune on the GPU. **OpenGL · frame copy** uses GPU rendering and copies pixels back to memory. The frame counter includes redraws. The dropped count comes from mpv and excludes frames skipped by the desktop compositor.

- **HDR output** requires an HDR-enabled Wayland desktop with color management. At startup every active output must report PQ or HLG with a usable peak brightness. Rune uses the lowest reported peak and checks that its window accepts linear floating-point frames. The panel's HDR capability alone is insufficient. Enable HDR in the desktop first, restart Rune after a display change and check for **HDR · scRGB** in playback information.
- **SDR output** is automatic on X11, mixed HDR and SDR desktops and displays without complete HDR information. The player maps HDR10 and HLG highlights into SDR. Select **GPU with SDR tone mapping** to force this path. Use **GPU with frame copy** if sharing video buffers causes problems.
- **Software** is also available when a driver cannot create a GPU video renderer. On this path FFmpeg's zscale and tonemap filters convert PQ and HLG to SDR. **Vulkan HDR fallback** requests libplacebo instead when hardware decoding is enabled. If frames still arrive as HDR, Rune retries on the CPU. The first frames can appear before conversion starts. CPU conversion can be slow at 4K.
- **Dolby Vision** uses FFmpeg's libplacebo filter and Vulkan to convert supported sources to BT.2020 PQ on the GPU renderer. Hardware-decoded Dolby Vision frames pass through system memory for this filter. If **DV conversion** shows **Unavailable**, colors may be wrong. Choose an HDR10 or SDR stream. Profile 5 was tested. Other profiles remain unverified. The client does not send Dolby Vision metadata to the display.
- **HDR10+** streams play using their HDR10 picture. Do not rely on scene-by-scene brightness adjustments. On the RTX 5070, all 192 frames of the test clip rendered identically with and without the dynamic metadata on both HDR and SDR outputs.
- For MPEG-DASH, a manifest link ending in `.mpd` opens directly with a workaround for a seek and shutdown issue in FFmpeg 9.1. When mpv lists its supported formats, the player also handles HTTP links that hide the file type. It tries the other formats first. An unrecognized format triggers one more request with the DASH settings. Servers that accept a link only once may need a direct `.mpd` link.

## Desktop preferences

On Hyprland, Sway, niri and river, disabling **Quit on close** sends the window to the system tray when a tray host is available. Open it from the tray icon. If the tray host disappears, the window returns. Without a tray host, the close button offers **Quit** or **Cancel**. **Ctrl+Q** always quits.

In **Settings → Playback and app**, use **Custom mpv config → Select…** to import supported playback options from a local `mpv.conf` file of up to 128 KiB. The client keeps validated settings for this profile on this device. It skips scripts, profiles, filenames, arbitrary network options and unrecognized settings. Use **Reset** to remove imported options. Changes apply the next time the player starts. For the separate external mpv process, **Settings → Player → Advanced → Use my config and scripts in external mpv** lets your own mpv scripts run with access to the media URL. It is off by default.

**Show watching activity on Discord** is off by default. Enabling it requires the public numeric Application ID for your own Discord application and a running Discord desktop client. Never enter a token. While enabled, the app shares catalog titles and playback progress with Discord. Direct media links and local files are excluded. Disable the option to stop sharing and remove the saved Application ID.

## Local data and recovery

The signed-in profile is saved to Secret Service under `org.stremio-rune.desktop.profile`. The app stores a marker in place of that profile on disk. Guest settings, library, stream history, search data, add-on state and download records use private files under `$XDG_DATA_HOME/stremio-rune`. Media and add-on URLs can contain access tokens. Treat these files as private. They are not all encrypted. The client keeps separate local service data and download records inside `profiles/`. The files you save in Downloads remain accessible to the same Linux user. Signed-in artwork stays in memory and is discarded on profile changes. Guest artwork can be cached under `$XDG_CACHE_HOME/stremio-rune/artwork/guest`.

When the runtime is known, Rune saves the position of a movie or episode in the recent library about every 15 seconds. It also saves a completed seek while paused. These extra saves stay local. If the app exits unexpectedly, the next launch uses the saved position and normal Stremio sync can send it to your account. You can lose progress since the last save. Stremio Core compares modification times in whole seconds. If a paused seek and the previous account save occur in the same second, the position can remain local after a restart until you play or pause again. Live streams and videos without a recent library record do not use these extra saves.

For a nonseekable MPEG transport stream, the end of the buffer can move as data arrives. Rune ignores that estimate when it decides whether you have watched enough of a video. If you close a movie or episode before its runtime is known, Rune keeps the position. You may need to choose a seekable stream for the same video to resume. Live channels have separate history.

If the keyring goes offline during logout, a pending logout marker prevents reuse of the previous session. Reconnect the keyring and restart Rune to finish removal. If startup reports a missing profile, unlock the keyring and select **Retry**. **Temporary session** or the `--temporary` flag opens a separate guest store that is removed on clean exit. Account operations in a temporary session still contact Stremio if you choose to sign in.

## Build from source

Use Rust 1.99 or newer, Git, a C/C++ toolchain, CMake, pkg-config, libudev, GBM and libmpv client API 2.3 or newer. A working Wayland or X11 desktop and graphics driver are required to display the window. For the streaming runtime preparation step, install curl, GNU tar, xz and sha256sum.

```sh
cargo build --release --locked
tools/prepare-runtime target/release
./target/release/stremio-rune
```

Use `tools/prepare-runtime target/debug` for debug builds. The script downloads and verifies the server and Node.js. If you omit preparation, the app can use an existing server. With a system Node.js installation, **Settings → Streaming → Download and start** can also fetch the server script.

Run `tools/package` to build a separate x86-64 archive and SHA-256 file in `target/dist`. The archive excludes account data, add-on configurations and test fixtures.

## Verification and scope

The test suite uses generated video, a local add-on, a private torrent peer, simulated Stremio account responses and a simulated Cast receiver. Some guest views contact public metadata services. The X11 and Wayland tests run regular native windows in isolated displays. See [TESTING.md](TESTING.md) for commands and dependencies.

The reference layout and major flows are implemented natively. Pixel comparisons show differences in text rendering, artwork, platform-specific controls and spacing. A live read-only check verified Stremio link sign-in, library loading and a repeat add-on read. Account writes and profile recovery use simulated Stremio responses in the tests. Live Facebook and Apple sign-in, third-party subscriptions, physical Cast receivers and controllers remain unverified. The guest library works locally. Add-on installation and removal open a confirmation dialog. Web-only player frames open in the default browser and use its controls. The translations follow the pinned Stremio files, with an English fallback for missing strings.

## License

The original Stremio Rune source code, tests, tools and documentation use the [MIT License](LICENSE.md).

Third-party material keeps its own licenses. The default build embeds [Stremio Web assets under GPL version 2](licenses/Stremio-Web.txt). See [third-party notices](THIRD_PARTY.md) for the asset list, credits and distribution terms.
