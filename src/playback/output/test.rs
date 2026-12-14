//! End-to-end color check: real HEVC decode, libmpv, EGL export, Vulkan
//! import, Rune's surface shader, then a read from a simulated FP16 window.
use std::{
    process::Command,
    time::{Duration, Instant},
};

use super::*;
use crate::display::Display;
use rune::{
    native_surface::{self, SurfaceDraw, SurfaceRenderer},
    wgpu::*,
};
use rune_playback::{DecoderOptions, OpenOptions, Player, PlayerConfig, Presenter, Renderer};

const SIZE: Extent3d = Extent3d {
    width: 320,
    height: 180,
    depth_or_array_layers: 1,
};
const FORMAT: TextureFormat = TextureFormat::Rgba16Float;
const ROW: u32 = SIZE.width * 8;

struct Window {
    device: Device,
    queue: Queue,
    renderer: SurfaceRenderer,
    surface: NativeSurface,
}

impl Window {
    fn new() -> Self {
        let mut config = InstanceDescriptor::new_without_display_handle();
        config.backends = Backends::VULKAN;
        let instance = Instance::new(config);
        let adapter =
            futures::executor::block_on(instance.request_adapter(&RequestAdapterOptions {
                power_preference: PowerPreference::HighPerformance,
                ..Default::default()
            }))
            .unwrap();
        let (device, queue) =
            futures::executor::block_on(adapter.request_device(&DeviceDescriptor {
                required_features: Features::VULKAN_EXTERNAL_MEMORY_DMA_BUF,
                ..Default::default()
            }))
            .unwrap();
        native_surface::note_device(&device, true);
        let renderer = SurfaceRenderer::new(&device, FORMAT);
        let surface = NativeSurface::new();
        Self {
            device,
            queue,
            renderer,
            surface,
        }
    }

    fn sample(&mut self) -> [f32; 5] {
        let Self {
            device,
            queue,
            renderer,
            surface,
        } = self;
        let draw = SurfaceDraw::new(surface.clone(), [0., 0., 320., 180.]);
        renderer.prepare(device, queue, &[draw], (SIZE.width, SIZE.height));
        assert_eq!(surface.last_error(), None);
        let target = device.create_texture(&TextureDescriptor {
            label: None,
            size: SIZE,
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: FORMAT,
            usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = target.create_view(&Default::default());
        let data = device.create_buffer(&BufferDescriptor {
            label: None,
            size: u64::from(ROW),
            usage: BufferUsages::MAP_READ | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&Default::default());
        renderer.encode_waits(&mut encoder);
        {
            let mut pass = encoder.begin_render_pass(&RenderPassDescriptor {
                color_attachments: &[Some(RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: Operations {
                        load: LoadOp::Clear(Color::BLACK),
                        store: StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            renderer.draw(&mut pass, 0);
        }
        encoder.copy_texture_to_buffer(
            TexelCopyTextureInfo {
                origin: Origin3d { x: 0, y: 90, z: 0 },
                ..target.as_image_copy()
            },
            TexelCopyBufferInfo {
                buffer: &data,
                layout: TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(ROW),
                    rows_per_image: Some(1),
                },
            },
            Extent3d { height: 1, ..SIZE },
        );
        let index = renderer.submit(queue, encoder);
        let slice = data.slice(..);
        slice.map_async(MapMode::Read, |r| r.unwrap());
        device
            .poll(PollType::Wait {
                submission_index: Some(index),
                timeout: Some(Duration::from_secs(6)),
            })
            .unwrap();
        let bytes = slice.get_mapped_range().unwrap();
        for (i, &pair) in bytes.as_chunks::<2>().0.iter().enumerate() {
            let value = half::f16::from_le_bytes(pair);
            assert!(
                value.is_finite(),
                "invalid linear color at x={}: {value}",
                i / 4
            );
        }
        [16, 40, 120, 200, 280].map(|x| {
            let channel = |i: usize| {
                let off = x * 8 + i * 2;
                half::f16::from_le_bytes([bytes[off], bytes[off + 1]]).to_f32()
            };
            assert!((channel(3) - 1.).abs() < 0.01);
            let [r, g, b] = [0, 1, 2].map(channel);
            // An encoded neutral patch can differ by a few quantization
            // levels between channels. Check chroma and measure luminance.
            assert!((r - g).abs().max((g - b).abs()) * 80. < 5.);
            (0.2126 * r + 0.7152 * g + 0.0722 * b) * 80.
        })
    }
}

fn clip(dir: &std::path::Path, kind: &str) -> std::path::PathBuf {
    let params = match kind {
        "pq" | "seek" => {
            "hdr10=1:colorprim=9:transfer=16:colormatrix=9:max-cll=4000,250:master-display=G(13250,34500)B(7500,3000)R(34000,16000)WP(15635,16450)L(40000000,50)"
        }
        "hlg" => "colorprim=9:transfer=18:colormatrix=9",
        _ => "colorprim=1:transfer=1:colormatrix=1",
    };
    let file = dir.join(format!("{kind}.mkv"));
    // PQ code values for 0, 100, 1000 and 4000 nits, also used as HLG and SDR.
    let pattern = if kind == "seek" {
        // A seek across the one-second mark changes 100 to 4000 nits.
        "nullsrc=s=320x180:r=24:d=3,format=yuv420p10le,geq=lum='if(lt(N,24),509,855)':cb=512:cr=512"
    } else {
        // Include a strip below limited-range black. It maps to exact zero
        // before tone mapping, even if the decoder rounds nominal black up.
        concat!(
            "nullsrc=s=320x180:r=24:d=1,format=yuv420p10le,",
            "geq=lum='if(lt(X,32),48,if(lt(X,80),64,",
            "if(lt(X,160),509,if(lt(X,240),723,855))))':cb=512:cr=512"
        )
    };
    let options = format!("pools=2:frame-threads=2:log-level=error:repeat-headers=1:{params}");
    let status = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-nostdin",
            "-f",
            "lavfi",
            "-i",
            pattern,
            "-c:v",
            "libx265",
            "-preset",
            "ultrafast",
            "-x265-params",
            &options,
        ])
        .arg(&file)
        .status()
        .unwrap();
    assert!(status.success());
    file
}

fn test_player(output: VideoOutput) -> (Player, std::sync::mpsc::Receiver<()>) {
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let player = Player::with_output(
        PlayerConfig {
            audio_output: Some("null".into()),
            max_frame_size: (320, 180),
            on_redraw: Some(Arc::new(move || {
                let _ = tx.try_send(());
            })),
        },
        DecoderOptions {
            hardware_decoding: true,
            ..Default::default()
        },
        &Default::default(),
        output,
    )
    .unwrap();
    (player, rx)
}

fn intercept(
    window: &Window,
    display: &Display,
    wrap: impl Fn(Presenter) -> Presenter + Send + 'static,
) -> VideoOutput {
    let VideoOutput::Shared {
        peak_nits,
        target,
        import,
    } = shared(VideoMode::Auto, &window.surface, display)
    else {
        unreachable!()
    };
    VideoOutput::Shared {
        peak_nits,
        target,
        import: Box::new(move |image| import(image).map(&wrap)),
    }
}

#[test]
#[ignore = "requires hardware EGL, Vulkan DMA-BUF and FFmpeg with libx265"]
fn replacement_during_presentation() {
    use std::sync::{Mutex, mpsc::channel};
    let mut window = Window::new();
    let dir = tempfile::tempdir().unwrap();
    let path = clip(dir.path(), "pq");
    let mut display = Display::simulated(420);
    display.begin_frame(rune::compose::DeviceKey::next(), true, None);

    // Stop the first presentation between the producer's generation check
    // and the native surface submission. Replace the device during the gap.
    let (tx, arrived) = channel();
    let first = Arc::new(Mutex::new(Some(tx)));
    let (reported, results) = channel();
    let output = intercept(&window, &display, move |present| {
        let first = first.clone();
        let reported = reported.clone();
        Box::new(move |id, done| {
            if let Some(tx) = first.lock().unwrap().take() {
                let (resume, resume_rx) = channel();
                tx.send(resume).unwrap();
                resume_rx
                    .recv_timeout(Duration::from_secs(7))
                    .map_err(|_| "test timed out")?;
            }
            let result = present(id, done);
            let _ = reported.send((id, result.is_ok()));
            result
        })
    });
    let (player, _redraws) = test_player(output);
    let checked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        player
            .open(
                path.to_str().unwrap(),
                &OpenOptions {
                    paused: true,
                    ..Default::default()
                },
            )
            .unwrap();
        let timeout = Duration::from_secs(5);
        let resume = arrived.recv_timeout(timeout).unwrap();
        display.begin_frame(
            rune::compose::DeviceKey::next(),
            true,
            Some((&player, &window.surface)),
        );
        resume.send(()).unwrap();
        let stale = results.recv_timeout(timeout).unwrap();
        let next = results.recv_timeout(timeout).unwrap();
        eprintln!("accepted submissions before and after replacement: {stale:?}, {next:?}");
        assert!(!stale.1 && next.1 && next.0 > stale.0);
        assert!((window.sample()[2] - 100.).abs() < 6.);
    }));
    player.shutdown();
    checked.unwrap_or_else(|e| std::panic::resume_unwind(e));
}

#[test]
#[ignore = "requires hardware EGL, Vulkan DMA-BUF and FFmpeg with libx265"]
fn paused_seek_under_backpressure() {
    let mut window = Window::new();
    let dir = tempfile::tempdir().unwrap();
    let path = clip(dir.path(), "seek");
    let mut display = Display::simulated(420);
    display.begin_frame(rune::compose::DeviceKey::next(), true, None);
    // Keep every lease until the test returns it, even if Rune skips the
    // corresponding frame. The fourth picture is the only one it samples.
    let (tx, leases) = std::sync::mpsc::channel();
    let (player, redraws) = test_player(intercept(&window, &display, move |present| {
        let tx = tx.clone();
        Box::new(move |serial, done| {
            present(serial, Box::new(|_| {}))?;
            tx.send(done).map_err(|_| "test finished".to_owned())
        })
    }));
    let checked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let wait = |pos: f64, paused: bool| {
            let until = Instant::now() + Duration::from_secs(6);
            loop {
                let s = player.state();
                assert_eq!(s.error, None);
                if s.paused == paused && !s.seeking && s.position.is_some_and(|t| t >= pos) {
                    assert_eq!(s.renderer, Renderer::Hdr(420));
                    assert!(player.latest_frame().is_none());
                    return;
                }
                redraws
                    .recv_timeout(until.saturating_duration_since(Instant::now()))
                    .expect("seek or playback stalled");
            }
        };
        player
            .open(path.to_str().unwrap(), &OpenOptions::default())
            .unwrap();
        wait(0.45, false);
        player.set_paused(true).unwrap();
        wait(0.45, true);
        let mut held = leases.try_iter().collect::<Vec<_>>();
        assert_eq!(held.len(), 4);
        player.seek(1.6).unwrap();
        wait(1.55, true);
        let before = window.sample();
        assert!(before.iter().all(|v| (*v - 100.).abs() < 6.));
        drop(held.remove(0));
        let _new = leases
            .recv_timeout(Duration::from_secs(3))
            .expect("no repaint");
        let after = window.sample();
        eprintln!("paused seek with held buffers, cd/m²: {before:?} -> {after:?}");
        assert!(after.iter().all(|v| (*v - 420.).abs() < 10.));
        assert!(player.state().paused);
    }));
    player.shutdown();
    checked.unwrap_or_else(|e| std::panic::resume_unwind(e));
}

#[test]
#[ignore = "requires hardware EGL, Vulkan DMA-BUF and FFmpeg with libx265"]
fn change_desktop_hdr_while_paused() {
    let mut window = Window::new();
    let dir = tempfile::tempdir().unwrap();
    let path = clip(dir.path(), "pq");
    let (mut display, desktop) = Display::simulated_changes();
    display.begin_frame(rune::compose::DeviceKey::next(), true, None);
    let (player, rx) = test_player(shared(VideoMode::Auto, &window.surface, &display));
    let checked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        player
            .open(
                path.to_str().unwrap(),
                &OpenOptions {
                    paused: true,
                    ..Default::default()
                },
            )
            .unwrap();
        let wait = |renderer, previous| {
            let until = Instant::now() + Duration::from_secs(4);
            loop {
                let s = player.state();
                assert_eq!(s.error, None);
                if s.paused
                    && s.position.is_some()
                    && s.renderer == renderer
                    && s.rendered_frames > previous
                {
                    return s;
                }
                rx.recv_timeout(until.saturating_duration_since(Instant::now()))
                    .unwrap_or_else(|_| panic!("expected {renderer:?}, got {:?}", s.renderer));
            }
        };
        let initial = wait(Renderer::DmaBuf, 0);
        let mut frames = initial.rendered_frames;
        for peak in [Some(417), Some(600), None, Some(420)] {
            desktop.send(peak).unwrap();
            assert!(display.poll(Some(&player)));
            let s = wait(peak.map_or(Renderer::DmaBuf, Renderer::Hdr), frames);
            assert_eq!(s.position, initial.position);
            frames = s.rendered_frames;
            let levels = window.sample();
            eprintln!("desktop peak {peak:?}, measured cd/m²: {levels:?}");
            if let Some(peak) = peak {
                assert!((levels[2] - 100.).abs() < 6.);
                assert!((levels[4] - f32::from(peak)).abs() < 15.);
            } else {
                assert!(levels[4] <= 81. && levels[4] > levels[3]);
            }
        }
    }));
    player.shutdown();
    checked.unwrap_or_else(|e| std::panic::resume_unwind(e));
}

#[test]
#[ignore = "requires hardware EGL, Vulkan DMA-BUF and FFmpeg with libx265"]
fn extended_linear_video() {
    let mut window = Window::new();
    let dir = tempfile::tempdir().unwrap();
    let mut display = Display::simulated(420);
    display.begin_frame(rune::compose::DeviceKey::next(), true, None);
    let (player, rx) = test_player(shared(VideoMode::Auto, &window.surface, &display));
    // Also close the decoder before unloading driver libraries on a test
    // failure. Player's normal Drop is deliberately non-blocking.
    let checked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut sample = |kind: &str| {
            let path = clip(dir.path(), kind);
            player
                .open(path.to_str().unwrap(), &OpenOptions::default())
                .unwrap();
            let until = Instant::now() + Duration::from_secs(8);
            loop {
                let s = player.state();
                assert_eq!(s.error, None);
                if !s.loading && s.eof {
                    assert_eq!(s.renderer, Renderer::Hdr(420));
                    // Both HDR samples use the same output matrix. Opening
                    // the HLG file must not clear an unchanged property.
                    let expected = if matches!(kind, "pq" | "hlg") {
                        "bt.2020-ncl"
                    } else {
                        "bt.709"
                    };
                    assert_eq!(s.output_matrix.as_deref(), Some(expected));
                    break;
                }
                rx.recv_timeout(until.saturating_duration_since(Instant::now()))
                    .expect("end of sample");
            }
            let nits = window.sample();
            eprintln!("{kind} in scRGB, cd/m²: {nits:?}");
            nits
        };
        let levels = [sample("sdr"), sample("pq"), sample("hlg"), sample("after")];
        // Keep the first Vulkan device alive, with the final frame still
        // imported. A new device cannot reuse that frame's direct import.
        let mut replacement = Window::new();
        replacement.surface = window.surface.clone();
        let paused = player.state();
        assert!(paused.eof && paused.paused);
        let device = rune::compose::DeviceKey::next();
        let video = Some((&player, &window.surface));
        display.begin_frame(device, true, video);
        let until = Instant::now() + Duration::from_secs(3);
        while player.state().rendered_frames == paused.rendered_frames {
            rx.recv_timeout(until.saturating_duration_since(Instant::now()))
                .expect("paused video was not redrawn on the replacement device");
        }
        let restored = replacement.sample();
        eprintln!("paused frame after device replacement, cd/m²: {restored:?}");
        assert!(
            restored
                .iter()
                .zip(levels[3])
                .all(|(x, y)| (*x - y).abs() < 1.)
        );
        assert_eq!(player.state().position, paused.position);
        // The same device can present to a new window with an SDR format.
        // Test both directions without a seek, reload or playback event.
        rune::compose::Compositor::release_gpu(&mut display);
        display.begin_frame(device, false, video);
        let until = Instant::now() + Duration::from_secs(3);
        while player.latest_frame().is_none() {
            rx.recv_timeout(until.saturating_duration_since(Instant::now()))
                .expect("no paused picture after changing to SDR");
        }
        let fallback = player.latest_frame().unwrap();
        assert!(fallback.pixels[(90 * 320 + 280) * 4].abs_diff(228) <= 4);
        display.begin_frame(device, true, video);
        while player.state().renderer != Renderer::Hdr(420) {
            rx.recv_timeout(until.saturating_duration_since(Instant::now()))
                .expect("no paused picture after changing back to HDR");
        }
        let resumed = replacement.sample();
        eprintln!("paused HDR after same-device SDR switch, cd/m²: {resumed:?}");
        assert!(
            resumed
                .iter()
                .zip(restored)
                .all(|(x, y)| (*x - y).abs() < 1.)
        );
        assert_eq!(player.state().position, paused.position);
        // Simulate loss of the extended swapchain. Even the first rejected
        // image must still be viewable on an ordinary sRGB surface.
        rune::compose::Compositor::release_gpu(&mut display);
        for kind in ["pq", "sdr"] {
            let path = dir.path().join(format!("{kind}.mkv"));
            player
                .open(path.to_str().unwrap(), &OpenOptions::default())
                .unwrap();
            let until = Instant::now() + Duration::from_secs(8);
            let f = loop {
                let state = player.state();
                assert_eq!(state.error, None);
                if !state.loading
                    && state.eof
                    && let Some(frame) = player.latest_frame()
                {
                    assert_eq!(state.renderer, Renderer::OpenGl);
                    break frame;
                }
                rx.recv_timeout(until.saturating_duration_since(Instant::now()))
                    .expect("sRGB fallback");
            };
            let bytes = [40, 120, 200, 280].map(|x| f.pixels[(90 * 320 + x) * 4]);
            eprintln!("{kind} after output loss, sRGB: {bytes:?}");
            assert!(
                bytes[0] < 5 && bytes[1] > 90 && bytes[3] > bytes[2] && bytes[2] > bytes[1] + 25
            );
            if kind == "sdr" {
                assert!(bytes[3].abs_diff(228) <= 4);
            }
        }
        levels
    }));
    player.shutdown();
    let [before, pq, hlg, after] = checked.unwrap_or_else(|e| std::panic::resume_unwind(e));
    assert!((pq[2] - 100.).abs() < 6. && (pq[4] - 420.).abs() < 10.);
    for [below_black, black, middle, bright, peak] in [pq, hlg] {
        assert!(below_black.abs() < 1. && black.abs() < 1.);
        assert!(bright > middle + 50. && peak > bright + 10.);
        assert!(peak < 430.);
    }
    assert!((before[4] - 159.).abs() < 6.);
    assert!(before.iter().zip(after).all(|(a, b)| (a - b).abs() < 1.));
}
