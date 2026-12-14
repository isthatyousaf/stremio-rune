//! Optional checks against real EGL and GBM devices. All audio goes to null.
mod common;

use std::{
    fs,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    time::Duration,
};

use common::{Harness, ffmpeg, subtitle, tmp, video};
use rune_playback::{Import, ImportTarget, OpenOptions, Renderer, TrackKind, VideoOutput};

fn open(output: VideoOutput, paused: bool) -> Harness {
    let h = Harness::with_output((320, 240), Default::default(), output);
    h.player
        .open(
            video().to_str().unwrap(),
            &OpenOptions {
                paused,
                ..Default::default()
            },
        )
        .unwrap();
    h
}

fn shared(import: Import) -> VideoOutput {
    shared_format(import, None)
}

fn shared_format(import: Import, peak_nits: Option<u16>) -> VideoOutput {
    // This fixture consumes a buffer directly. Use the render node's own
    // native layout, without requiring a Vulkan window or a compositor.
    let render_node = std::env::var_os("RUNE_TEST_RENDER_NODE")
        .map_or_else(|| PathBuf::from("/dev/dri/renderD128"), PathBuf::from);
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&render_node)
        .unwrap();
    let device = gbm::Device::new(file).unwrap();
    let format = if peak_nits.is_some() {
        gbm::Format::Abgr16161616f
    } else {
        gbm::Format::Abgr8888
    };
    let bo = device
        .create_buffer_object::<()>(320, 240, format, gbm::BufferObjectFlags::RENDERING)
        .unwrap();
    let formats = vec![(format as u32, u64::from(bo.modifier()))];
    VideoOutput::Shared {
        peak_nits,
        target: Box::new(move || {
            Some(ImportTarget {
                render_node: render_node.clone(),
                formats: formats.clone(),
            })
        }),
        import,
    }
}

#[test]
#[ignore = "requires hardware EGL"]
fn gpu_orientation_resize_and_subtitles_without_hwdec() {
    let h = Harness::with_output((320, 240), Default::default(), VideoOutput::OpenGl);
    fs::create_dir_all(tmp()).unwrap();
    let path = tmp().join("top-red-bottom-blue.mkv");
    ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "color=red:s=320x240:d=2,drawbox=x=0:y=120:w=320:h=120:c=blue:t=fill",
        "-c:v",
        "ffv1",
        path.to_str().unwrap(),
    ]);
    h.player
        .open(
            path.to_str().unwrap(),
            &OpenOptions {
                paused: true,
                ..Default::default()
            },
        )
        .unwrap();
    let (s, frame) = h.wait("paused red/blue picture", |s, f| {
        !s.loading && s.paused && f.is_some_and(|f| f.pixels[4 * (60 * 320 + 160)] > 190)
    });
    assert_eq!(s.renderer, Renderer::OpenGl);
    assert!(s.gpu.is_some() && s.hwdec.is_none());
    let plain = frame.unwrap();
    assert_eq!(plain.pixels.len(), 320 * 240 * 4);
    assert!(plain.pixels.as_chunks::<4>().0.iter().all(|p| p[3] == 255));
    let bottom = 4 * (180 * 320 + 160);
    assert!(plain.pixels[bottom] < 50 && plain.pixels[bottom + 2] > 190);
    h.player
        .add_subtitle(
            subtitle().to_str().unwrap(),
            Some("Native subtitles"),
            None,
            true,
        )
        .unwrap();
    let (_, with_text) = h.wait("painted subtitle", |s, f| {
        s.selected_track(TrackKind::Subtitle).is_some()
            && f.is_some_and(|f| {
                f.pixels[bottom..]
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .filter(|p| p[0] > 200 && p[1] > 200)
                    .count()
                    > 10
            })
    });
    assert!(with_text.unwrap().serial > plain.serial);
    h.player.set_max_frame_size(160, 160);
    let (_, small) = h.wait("resize while paused", |_, f| {
        f.is_some_and(|f| (f.width, f.height) == (160, 120))
    });
    assert_eq!(small.unwrap().pixels.len(), 160 * 120 * 4);
    h.player.stop().unwrap();
    h.wait("stopped", |s, f| s.idle && f.is_none());
    h.player.shutdown();
}

#[test]
#[ignore = "requires hardware EGL and GBM"]
fn gpu_shared_buffers_are_leased_and_reused() {
    let created = Arc::new(AtomicUsize::new(0));
    let count = created.clone();
    let (tx, rx) = mpsc::channel();
    let h = open(
        shared(Box::new(move |image| {
            let index = count.fetch_add(1, Ordering::Relaxed);
            assert_eq!(image.size, [320, 240]);
            assert!(image.stride >= 320 * 4);
            let tx = tx.clone();
            Some(Box::new(move |id, done| {
                let _hold_fd = &image.fd;
                tx.send((id, index, done)).map_err(|_| "closed".to_owned())
            }))
        })),
        false,
    );
    let next = || rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let (id, first, held) = next();
    let mut reused = false;
    for _ in 0..12 {
        let (serial, index, release) = next();
        assert!(serial > id);
        assert_ne!(index, first, "the producer reused a buffer in flight");
        release(Ok(()));
    }
    drop(held); // The consumer skipped this frame without reading it.
    for _ in 0..8 {
        let (_, index, release) = next();
        reused |= index == first;
        release(Ok(()));
    }
    assert!(reused && created.load(Ordering::Relaxed) <= 4);
    assert_eq!(h.player.state().renderer, Renderer::DmaBuf);
    assert!(h.player.latest_frame().is_none());
    h.player.shutdown();
}

#[test]
#[ignore = "requires hardware EGL and GBM"]
fn gpu_failed_read_repaints_paused_frame() {
    let (tx, rx) = mpsc::channel();
    let h = open(
        shared(Box::new(move |_| {
            let tx = tx.clone();
            Some(Box::new(move |_, release| {
                tx.send(release).map_err(|_| "closed".into())
            }))
        })),
        true,
    );
    h.wait("shared while paused", |s, f| {
        s.paused && !s.loading && s.renderer == Renderer::DmaBuf && f.is_none()
    });
    let failed = rx.recv_timeout(Duration::from_secs(3)).unwrap();
    failed(Err("lost import".into()));
    let (s, f) = h.wait("paused frame read back", |s, f| s.paused && f.is_some());
    assert_eq!(s.renderer, Renderer::OpenGl);
    assert!(f.unwrap().pixels.iter().any(|&c| c != 0 && c != 255));
    h.player.set_paused(false).unwrap();
    h.wait("still playing", |s, f| {
        s.position.is_some_and(|p| p > 0.3) && f.is_some()
    });
    h.player.shutdown();
}

#[test]
#[ignore = "requires hardware EGL and GBM"]
fn gpu_declined_buffer_and_busy_pool_fall_back() {
    for hold in [false, true] {
        let (tx, rx) = mpsc::channel();
        let h = open(
            shared(Box::new(move |_| {
                if !hold {
                    return None;
                }
                let tx = tx.clone();
                Some(Box::new(move |_, release| {
                    tx.send(release).map_err(|_| "closed".into())
                }))
            })),
            false,
        );
        let (s, _) = h.wait("frame copy", |s, f| {
            s.position.is_some_and(|p| p > 0.4) && f.is_some()
        });
        assert_eq!(s.renderer, Renderer::OpenGl);
        let leases = rx.try_iter().collect::<Vec<_>>();
        assert_eq!(leases.len(), if hold { 4 } else { 0 });
        if hold {
            drop(leases);
            h.wait("sharing resumed", |s, f| {
                s.renderer == Renderer::DmaBuf && f.is_none()
            });
            assert!(rx.recv_timeout(Duration::from_secs(2)).is_ok());
        }
        h.player.shutdown();
    }
}

#[test]
#[ignore = "requires hardware EGL and FP16 GBM"]
fn gpu_hdr_busy_pool_keeps_range_and_repaints_the_last_frame() {
    let (tx, rx) = mpsc::channel();
    let h = open(
        shared_format(
            Box::new(move |image| {
                assert_eq!(image.fourcc, gbm::Format::Abgr16161616f as u32);
                let tx = tx.clone();
                Some(Box::new(move |id, release| {
                    let _held = &image.fd;
                    tx.send((id, release)).map_err(|_| "closed".into())
                }))
            }),
            Some(420),
        ),
        false,
    );
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let (s, pixels) = h.wait("stalled HDR consumer", |s, _| {
            s.position.is_some_and(|t| t >= 0.5)
        });
        assert_eq!(s.renderer, Renderer::Hdr(420));
        assert!(pixels.is_none());
        let mut leases = rx.try_iter().collect::<Vec<_>>();
        assert_eq!(leases.len(), 4);
        h.player.set_paused(true).unwrap();
        h.wait("paused", |s, _| s.paused && !s.seeking);
        h.player.seek(1.5).unwrap();
        h.wait("paused seek", |s, _| {
            s.paused && !s.seeking && s.position.is_some_and(|p| (p - 1.5).abs() < 0.1)
        });
        // No further playback event is needed. Returning a slot must
        // update the paused picture even for a frame dropped by the UI.
        let (last, release) = leases.pop().unwrap();
        drop(release);
        let (next, done) = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(next > last);
        assert_eq!(h.player.state().renderer, Renderer::Hdr(420));
        assert!(h.player.latest_frame().is_none());
        done(Ok(()));
    }));
    h.player.shutdown();
    result.unwrap_or_else(|e| std::panic::resume_unwind(e));
}

#[test]
#[ignore = "requires EGL drivers disabled for this process"]
fn no_egl_still_plays() {
    assert_eq!(
        std::env::var("__EGL_VENDOR_LIBRARY_FILENAMES").as_deref(),
        Ok("/dev/null")
    );
    let h = open(VideoOutput::OpenGl, false);
    let (s, f) = h.wait("software fallback", |s, f| {
        s.position.is_some_and(|p| p > 0.3) && f.is_some()
    });
    assert_eq!(s.renderer, Renderer::Software);
    assert_eq!(s.gpu, None);
    assert_eq!(f.unwrap().pixels.len(), 320 * 240 * 4);
    h.player.shutdown();
}
