//! Set mpv's color target explicitly. The GPU renderer uses the same
//! settings for every frame, including seeks and subtitle redraws.
use crate::{Error, mpv::Mpv};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Target(pub Option<u16>);

pub(super) fn prepare(mpv: &Mpv, peak: Option<u16>) -> Result<(), Error> {
    for (name, value) in [
        ("scale", "spline36"),
        ("dscale", "mitchell"),
        ("correct-downscaling", "yes"),
        ("hdr-compute-peak", "no"),
    ] {
        let _ = mpv.set_option(name, value);
    }
    target(Target(peak), |name, value| mpv.set_option(name, value))
}

// The event thread applies the same color options as initialization. Leave
// scaling and the user's other playback settings alone during a mode change.
pub(super) fn change(mpv: &Mpv, requested: Target) -> Target {
    let apply = |name: &str, value: &str| mpv.set_color_option(name, value);
    if target(requested, apply).is_ok() {
        return requested;
    }
    let _ = target(Target(None), apply);
    Target(None)
}

fn target(
    Target(peak): Target,
    set: impl Fn(&str, &str) -> Result<(), Error>,
) -> Result<(), Error> {
    if let Some(nits) = peak {
        // mpv linear light uses 203 nits for 1.0. The final pass converts
        // this to the compositor's scRGB reference before presentation.
        set("target-prim", "bt.2020")?;
        set("target-trc", "linear")?;
        set("target-peak", &nits.to_string())?;
        set("tone-mapping-param", "default")?;
        set("tone-mapping", "bt.2390")?;
    } else {
        // Keep 1,000 and 4,000 nit highlights distinct on SDR.
        for (name, value) in [
            ("target-prim", "bt.709"),
            ("target-trc", "srgb"),
            ("target-peak", "203"),
            ("tone-mapping", "reinhard"),
            ("tone-mapping-param", "0.45"),
        ] {
            let _ = set(name, value);
        }
    }
    Ok(())
}
