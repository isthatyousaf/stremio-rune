# Linux reference

## Requirements

Stremio Rune runs on Wayland and X11. The bundled streaming service targets x86-64 Linux.

| Component | Requirements |
| --- | --- |
| Build | Git, Rust 1.99 or later, Cargo, C and C++ compilers, CMake, pkg-config, and development files for libudev, GBM, and libmpv (client API 2.3 or later) |
| Desktop | A graphics driver, EGL, GBM, libudev, libmpv, and AWS-LC |
| Runtime download | curl, GNU tar, xz, and sha256sum |
| Stremio Service | Node.js, `ffmpeg`, `ffprobe`, and `ps` |

On CachyOS, the desktop and service packages include `mpv`, `mesa`, `libglvnd`, `systemd-libs`, `libcrypto-awslc`, `ffmpeg`, and `procps-ng`. The preparation script supplies Node.js.

## Linux archive

`tools/package` builds the archive and its SHA-256 checksum in `target/dist`. The executable expects the bundled `stremio-service` folder beside it.

The optional `./install.sh` command adds a desktop launcher without changing default file or link handlers. It installs these files for the current user.

| Item | Location |
| --- | --- |
| Client | `~/.local/bin/stremio-rune` |
| Service | `~/.local/lib/stremio-rune/stremio-service/` |
| Launcher | `$XDG_DATA_HOME/applications/org.stremio.Rune.desktop` |
| Icon | `$XDG_DATA_HOME/icons/hicolor/512x512/apps/org.stremio.Rune.png` |

`$XDG_DATA_HOME` defaults to `~/.local/share`. Removing the installed files leaves downloaded videos, local data, and any saved login in place.

## Account and profiles

The desktop keyring stores the signed-in profile and pending add-on edits. Rune supports GNOME Keyring and KDE Wallet with Secret Service enabled. If the keyring was locked at startup, **Retry** checks it again.

Email sign-in runs in the app. Facebook and Apple sign-in use the browser. The guest account menu under **⋮** also offers **Continue in browser** and **Log in with a QR code**.

In **Settings → Manage profiles**, eligible primary accounts can change add-ons and catalog order for other profiles. **Import account** copies another account’s library and add-ons into a new or unlocked profile.

| Launch option | Behavior |
| --- | --- |
| `--temporary` | Opens a separate guest store. A clean exit removes it. Signing in still allows account changes. |
| `--verify-account` | Creates a real session through Stremio’s website. Checks the profile, library, and add-on order without editing the account or contacting add-ons. Discards the local session afterward. |

## Add-on sync

Returning to the window refreshes account details, add-ons, the library, and notifications. A profile switch or PIN unlock starts a fresh add-on read. A failed read pauses edits.

| Option in **Addons** | Effect |
| --- | --- |
| **Retry** | Fetches the list again without sending edits. |
| **Resolve → Save changes to this profile** | Reads the current list and saves pending edits that still apply, in order. |
| **Resolve → Discard local edits** | Restores the server list for this profile. |

Newer, changed, or protected server copies take priority over edits with a saved version. Early builds saved only a URL for removals. Those removals can affect an updated copy.

Recovery applies to one profile at a time, even after an interrupted change to all profiles. Logout discards pending edits for every profile on this device. Stremio replaces the entire list for a single-profile save, so simultaneous edits on different devices can conflict.

**Share** copies the full configured link. Anyone with that link may gain access to the provider account.

## Playback controls

| Key | Action |
| --- | --- |
| **Space** | Play or pause. Holding the key plays at twice the normal speed. |
| **Left**, **Right** | Seek backward or forward. |
| **Up**, **Down** | Raise or lower the volume. |
| **S** | Select subtitles. |
| **A** | Select an audio track. |
| **R** | Change playback speed. |
| **I** | Show the queue or episodes. |
| **Shift+N**, **Shift+P** | Play the next video or the previous local file. |
| **Shift+I** | Show playback information. |
| **F5** | Reload the current stream. |
| **Ctrl+/** | Show keyboard shortcuts. |
| **Ctrl+Q** | Quit, even when the window closes to the tray. |

Dropping several videos into the window creates a queue. The player accepts matching subtitle files such as `Episode.en.srt` alongside the video or during playback. It skips adjacent files unless you select them.

**Reload stream** becomes available four seconds into a stalled seek. For seekable videos with a known duration, it keeps the requested position, pause state, and mute setting. **Retry** reopens the same playlist entry.

## Video and HDR

**Settings → Playback and app → Video renderer** defaults to **Automatic (GPU)**. Renderer changes apply to the next video. **Hardware decoding** enables NVDEC on supported NVIDIA systems. The GPU can still render video that the CPU decodes.

| Playback information | Meaning |
| --- | --- |
| **Download speed** | Video data arriving from the server, averaged over the last few seconds. It names Real-Debrid if the video comes from there. It drops to zero when the buffer is full. HLS, DASH and Stremio Service streams show **Unavailable**. |
| **OpenGL → Vulkan · DMA-BUF** | The player shares video frames with Rune on the GPU. |
| **OpenGL · frame copy** | The GPU renders each frame and copies it to system memory. |
| **HDR · scRGB** | The Wayland compositor accepts linear HDR frames. |
| **SDR** | The player maps HDR highlights to SDR. The reason appears next to **SDR**. |

HDR requires Wayland color management and a window that accepts linear HDR frames. In **Automatic (GPU)**, Rune follows desktop HDR changes even while paused. All active displays must report HDR and a usable peak brightness. Rune uses the lowest reported peak. X11 and mixed HDR and SDR desktops use SDR.

**DV conversion** describes the intermediate video format. **Output** shows what Rune sends to the desktop. Dolby Vision conversion requires Vulkan and FFmpeg’s libplacebo filter. Tests cover Profile 5. If **DV conversion** reads **Unavailable**, colors can be wrong. HDR10+ uses the base HDR10 image. Rune does not pass dynamic metadata to the display.

## Streaming and downloads

Local files and ordinary HTTP streams play directly. Rune repeats a request for a remote video up to six times if the server does not respond or reports a temporary error. That includes HTTP 400 from Real-Debrid, which it sends for valid requests. If the connection is lost for good, playback stops with an error. The next episode does not start, and **Retry** continues from the same position. Web-only players open in the browser. **Open on YouTube** opens the watch page if Stremio Service cannot play a trailer.

A video from Real-Debrid can come from any of its download servers. Rune sends the first request to the server in the add-on’s link and to ten others, and plays from the one that answers first. It compares them again after 30 minutes. A server that fails, stays silent for 2.5 seconds, stops sending or is too slow for the video gives way to the next one. An error page, an incomplete reply, and a reply for another position or with another file size count as failures. Real-Debrid does not document that its servers are interchangeable. If the others stop working, Rune uses the one in the link. These servers never receive an add-on’s private headers.

A large film has its index at the end of the file, and mpv reads the start, the index and the start again before it plays. If the add-on tells the size of the file, Rune requests the last 4 MiB together with the start. It keeps the first download for ten seconds, so mpv can come back to it without a new connection.

Remote videos load ahead into memory, up to 1 GiB and no more than a quarter of the free memory. At 60 Mbit/s that is over two minutes.

By default Rune checks `127.0.0.1:11470` before starting its bundled service on demand. **Settings → Streaming** selects another server. Torrents can upload data to peers during playback or download.

**Downloads** depends on account permissions. Direct downloads use the `Stremio` folder in the desktop Downloads directory. Resume requires the same final URL, strong entity tag, and file size. A mismatch restarts the transfer. Private headers require a fresh **Download** action after restart.

**Cast** uses the local network. The connection uses TLS but does not verify the receiver’s identity. A receiver needs access to the stream or a running client to relay it.

## Desktop preferences

**Custom mpv config** imports supported options from a local `mpv.conf` file up to 128 KiB. The built-in player skips scripts. **Use my config and scripts in external mpv** gives external mpv scripts access to the media URL.

**Show watching activity on Discord** shares catalog titles and playback progress with the Discord desktop app. It excludes local files and direct links. The setting defaults to off and accepts a public Discord application ID.

## Local data and history

The desktop keyring stores the session under `org.stremio-rune.desktop.profile`. If the keyring goes offline during logout, Rune blocks the previous session and retries removal on restart.

Files in `$XDG_DATA_HOME/stremio-rune` can contain private media and add-on URLs in plain text. Downloads remain accessible to the same Linux user across profiles.

For recent titles with a known duration, Rune saves progress locally about every 15 seconds and after a paused seek. Stremio compares changes in whole seconds. A seek in the same second as an account save can stay local until playback resumes.

Closing a video before its duration arrives preserves the position. Resuming can require a seekable stream for the same episode.
