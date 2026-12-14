# rune-playback

In-window playback for the Rune Stremio client. System libmpv decodes the
stream and plays audio. It renders into an offscreen OpenGL texture or a
software RGBA buffer. The application owns the window.

## Use

```rust
let player = Player::new(PlayerConfig {
    audio_output: None,                 // tests use Some("null")
    max_frame_size: (width, height),    // video area in physical pixels
    on_redraw: Some(Arc::new(move || proxy.request_redraw())),
})?;
player.open(url, &OpenOptions { headers, start_position, paused: false })?;

// In the view:
if let Some(frame) = player.latest_frame() { /* frame.width, frame.height, frame.pixels (RGBA8) */ }
let state = player.state(); // position, duration, buffering, eof, tracks, error, ...
```

- `Player::new` and `with_decoder` use software output. The desktop client
  calls `Player::with_output`. `VideoOutput::OpenGl` uses an EGL context and
  returns RGBA pixels. `VideoOutput::Shared` also accepts a callback to
  import DMA-BUFs. When `state.renderer.shared()` is true, draw the imported
  surface. For other frames, draw the newest pixel buffer.
- A presenter retains its read callback until the GPU has finished reading
  the shared image. Call it with an error if import fails, including when
  playback is paused. Dropping an unused callback releases the buffer.
  When all four buffers are busy, SDR uses RGBA readback. HDR holds the last
  picture and redraws the current frame when the next buffer is free, even
  while paused. Call `Player::refresh_output` if the consumer replaces its
  GPU device or changes its surface format. A missing EGL driver selects
  software output.
- The shared path accepts a display peak in nits only for linear HDR
  windows. It exports FP16 linear BT.2020 with 80 nits at 1.0. The consumer
  must convert the primaries to extended sRGB for scRGB presentation. Failed
  HDR imports produce SDR pixels. Leave the peak unset on SDR desktops.
  When the desktop changes mode, call `Player::set_hdr_peak(Some(nits))`
  for HDR or `Player::set_hdr_peak(None)` for SDR. The player updates the
  color conversion and shared buffers without reopening the video.
- The GPU path tone maps PQ and HLG itself. The software path uses FFmpeg
  zscale and tonemap or, with both `hardware_decoding` and
  `gpu_video_processing`, tries the Vulkan libplacebo filter first.
  Dolby Vision conversion requires FFmpeg libplacebo and Vulkan.
  Check the input and filtered matrix and transfer in `PlaybackState`.
- The event thread sets network headers and demuxer options for each entry
  during mpv's `on_load` hook. A direct DASH link ending in `.mpd` opens
  with the DASH settings. On builds that list the FFmpeg formats, a remote
  entry of unknown format gets one retry at the same playlist index with
  those settings. HTTP status errors do not trigger this retry. A resume
  point follows playlist expansion and applies only to the first video.
- `reload_at(seconds)` interrupts a stalled read and reopens the current
  playlist entry with its request headers, volume, mute and pause state.
  Call it again after a failed reload to retry that entry. Wait for the
  new track list and restore any external subtitle file after loading.
- Each control method (`set_paused`, `seek`, `set_volume`, `set_speed`,
  `select_audio_track`, `add_subtitle`, the `set_subtitle_*` methods,
  `stop`) only queues a request and returns at once. Results show up in
  `state()`.
- The callback runs on a playback thread. It must be quick and must not own
  the `Player` (that would make a reference cycle) or call `shutdown`.
- `latest_frame()` keeps one frame, never a queue. Compare `serial` to skip
  frames you have already uploaded. Call `set_max_frame_size` when the window
  is resized; a paused frame is rendered again at the new size.
- Dropping the player stops playback without blocking. `shutdown()` waits
  until mpv has fully closed. Use it between videos. When leaving playback,
  a worker can call `shutdown_and_trim()` to also ask glibc to return unused
  heap pages to Linux. This affects the process heap. On other platforms
  both calls do the same work.
- At the end of a stream, `eof` and `paused` are true and the last frame
  stays on screen. To replay, call `seek` and then `set_paused(false)`.
- `LC_NUMERIC` must stay `"C"`. If it is not, libmpv fails to start.

## Build and test

```sh
unset CARGO_MAKEFLAGS MAKEFLAGS
cargo test -j 3                      # needs ffmpeg, GBM and libmpv >= 2.3 (pkg-config mpv)
cargo clippy -j 3 --all-targets -- -D warnings
cargo run --release --example probe -- <file-or-url> [max_w max_h]
```

From the project root, run `tests/check gpu hdr` for driver and color
checks. `tests/check streams` contacts public video hosts and requires
Internet access. See [TESTING.md](../../TESTING.md) for prerequisites.
