//! Real HEVC transfer metadata, decoded through the same SDR path as the UI.
mod common;

use common::{Harness, ffmpeg, tmp};
use rune_playback::{DecoderOptions, OpenOptions, Renderer, VideoOutput};

fn bands(h: &Harness, transfer: &str, params: &str) -> [u8; 4] {
    let dir = tmp().join(if h.player.state().renderer == Renderer::OpenGl {
        "color-gl"
    } else {
        "color"
    });
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("{transfer}.mkv"));
    // Limited-range 10-bit luma for black, 100, 1,000 and 4,000 nits
    // under ST 2084. The other transfer functions use the same codes.
    let pattern = concat!(
        "nullsrc=s=320x180:r=24:d=1,format=yuv420p10le,",
        "geq=lum='if(lt(X,80),64,if(lt(X,160),509,if(lt(X,240),723,855)))':cb=512:cr=512"
    );
    let opts = format!("pools=2:frame-threads=2:log-level=error:repeat-headers=1:{params}");
    let source = path.to_str().unwrap();
    ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        pattern,
        "-c:v",
        "libx265",
        "-preset",
        "ultrafast",
        "-x265-params",
        &opts,
        source,
    ]);
    h.player.open(source, &OpenOptions::default()).unwrap();
    let (state, frame) = h.wait(transfer, |s, f| s.error.is_some() || (s.eof && f.is_some()));
    assert_eq!(state.error, None);
    assert_eq!(state.video_size, Some((320, 180)));
    let frame = frame.unwrap();
    assert_eq!((frame.width, frame.height), (320, 180));
    let values = [40, 120, 200, 280].map(|x| frame.pixels[(90 * 320 + x) * 4]);
    eprintln!(
        "{transfer}: {values:?}, input {:?}, filtered {:?}",
        state.transfer, state.output_transfer
    );
    if state.renderer == Renderer::Software && matches!(transfer, "hdr10" | "hlg") {
        assert!(matches!(
            state.output_transfer.as_deref(),
            Some("bt.1886" | "srgb")
        ));
    }
    assert!(
        values[0] < 10 && values[1] > 95 && values[3] > 210,
        "{transfer}: {values:?}"
    );
    values
}

#[test]
#[ignore = "tests/check hdr requires FFmpeg with libx265, libplacebo and Vulkan"]
fn hdr_highlights_and_return_to_sdr() {
    verify(VideoOutput::Software, true);
}

#[test]
#[ignore = "tests/check hdr requires FFmpeg with libx265, zscale and tonemap"]
fn software_highlights_without_vulkan() {
    verify(VideoOutput::Software, false);
}

#[test]
#[ignore = "requires a hardware EGL driver"]
fn opengl_highlights_and_return_to_sdr() {
    verify(VideoOutput::OpenGl, true);
}

fn verify(output: VideoOutput, accelerated: bool) {
    let gpu = matches!(output, VideoOutput::OpenGl);
    let h = Harness::with_output(
        (320, 180),
        DecoderOptions {
            hardware_decoding: accelerated,
            gpu_video_processing: accelerated,
            ..Default::default()
        },
        output,
    );
    if gpu {
        assert_eq!(h.player.state().renderer, Renderer::OpenGl);
    }
    let sdr = "colorprim=1:transfer=1:colormatrix=1";
    let before = bands(&h, "sdr", sdr);
    let pq = bands(
        &h,
        "hdr10",
        concat!(
            "hdr10=1:colorprim=9:transfer=16:colormatrix=9:max-cll=4000,250:",
            "master-display=G(13250,34500)B(7500,3000)R(34000,16000)WP(15635,16450)L(40000000,50)"
        ),
    );
    let hlg = bands(&h, "hlg", "colorprim=9:transfer=18:colormatrix=9");
    let after = bands(&h, "after", sdr);
    for (a, b) in before.into_iter().zip(after) {
        assert!(
            a.abs_diff(b) <= 2,
            "the HDR filter affected the next SDR file"
        );
    }
    for levels in [pq, hlg] {
        assert!(
            levels[2] > levels[1].saturating_add(30) && levels[3] > levels[2].saturating_add(8),
            "highlight bands collapsed into white: {levels:?}"
        );
    }
}
