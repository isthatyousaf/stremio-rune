//! Set mpv's color target explicitly. The GPU renderer uses the same
//! settings for every frame, including seeks and subtitle redraws.
use crate::{Error, mpv::Mpv};

pub(super) fn prepare(mpv: &Mpv, peak: Option<u16>) -> Result<(), Error> {
    for (name, value) in [
        ("scale", "spline36"),
        ("dscale", "mitchell"),
        ("correct-downscaling", "yes"),
        ("hdr-compute-peak", "no"),
    ] {
        let _ = mpv.set_option(name, value);
    }
    if let Some(nits) = peak {
        // mpv linear light uses 203 nits for 1.0. The final pass converts
        // this to the compositor's scRGB reference before presentation.
        mpv.set_option("target-prim", "bt.2020")?;
        mpv.set_option("target-trc", "linear")?;
        mpv.set_option("target-peak", &nits.to_string())?;
        mpv.set_option("tone-mapping", "bt.2390")?;
    } else {
        // Keep 1,000 and 4,000 nit highlights distinct on SDR.
        for (name, value) in [
            ("target-prim", "bt.709"),
            ("target-trc", "srgb"),
            ("target-peak", "203"),
            ("tone-mapping", "reinhard"),
            ("tone-mapping-param", "0.45"),
        ] {
            let _ = mpv.set_option(name, value);
        }
    }
    Ok(())
}
