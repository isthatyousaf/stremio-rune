use std::collections::BTreeMap;

use crate::{Error, Mpv};

/// Playback-only settings imported from a user-selected mpv.conf. The player
/// never passes a path or arbitrary config text to mpv.
#[derive(Clone, Default)]
pub struct Tuning(BTreeMap<String, String>);

/// Permit scalar tuning only. Keep mpv in control of decoding the choices and
/// checking its own ranges, including differences between installed versions.
fn allowed(name: &str, value: &str) -> bool {
    if value.is_empty()
        || value.len() > 48
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"+-.".contains(&b))
    {
        return false;
    }
    let number = |min, max| value.parse::<f64>().is_ok_and(|n| (min..=max).contains(&n));
    match name {
        "volume" => number(0., 100.),
        "cache-secs" | "demuxer-readahead-secs" => number(0., 3600.),
        "network-timeout" => number(1., 300.),
        "cache-pause-wait" => number(0., 60.),
        "vd-lavc-threads" | "ad-lavc-threads" => number(0., 32.),
        "sub-margin-x" | "sub-margin-y" => number(0., 1024.),
        "audio-buffer" => number(0., 10.),
        "audio-resample-cutoff" => number(0., 1.),
        "sub-blur" => number(0., 20.),
        "sub-spacing" => number(-10., 10.),
        "cache"
        | "cache-pause"
        | "framedrop"
        | "deinterlace"
        | "hr-seek"
        | "hr-seek-framedrop"
        | "audio-pitch-correction"
        | "audio-normalize-downmix"
        | "audio-stream-silence"
        | "gapless-audio"
        | "sub-fix-timing"
        | "sub-hinting"
        | "sub-ass-vsfilter-color-compat"
        | "sws-allow-zimg"
        | "sws-fast"
        | "sws-scaler" => true,
        _ => false,
    }
}

impl Tuning {
    /// Import global playback options. Returns the validated values and the
    /// number of skipped lines. Named profiles, scripts and paths are ignored.
    pub fn parse(text: &str) -> Result<(Self, usize), Error> {
        let mpv = Mpv::create()?;
        let mut settings = BTreeMap::new();
        let mut skipped = 0;
        let mut global = true;
        for line in text.trim_start_matches('\u{feff}').lines() {
            let line = line.split('#').next().unwrap_or_default().trim();
            if line.is_empty() {
                continue;
            }
            if line.starts_with('[') {
                global = line == "[default]";
                skipped += usize::from(!global);
                continue;
            }
            let (name, value) = line.split_once('=').map_or_else(
                || {
                    line.strip_prefix("no-")
                        .map_or((line, "yes"), |option| (option, "no"))
                },
                |(name, value)| (name.trim(), value.trim()),
            );
            let value = unquote(value);
            if global && allowed(name, value) && mpv.set_option(name, value).is_ok() {
                settings.insert(name.to_owned(), value.to_owned());
            } else {
                skipped += 1;
            }
        }
        Ok((Self(settings), skipped))
    }

    /// The number of active overrides.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether the default playback settings are unchanged.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Normalized playback settings, suitable for private local storage.
    pub fn as_conf(&self) -> String {
        use std::fmt::Write;
        let mut text = String::new();
        for (key, value) in &self.0 {
            let _ = writeln!(text, "{key}={value}");
        }
        text
    }

    pub(super) fn apply(&self, mpv: &Mpv) -> Result<(), Error> {
        for (name, value) in &self.0 {
            mpv.set_option(name, value)?;
        }
        Ok(())
    }
}

fn unquote(value: &str) -> &str {
    for quote in ['"', '\''] {
        if let Some(inner) = value
            .strip_prefix(quote)
            .and_then(|s| s.strip_suffix(quote))
        {
            return inner;
        }
    }
    value
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_only_accepted_playback_values() {
        let (tuning, skipped) = Tuning::parse(
            "volume=33\ncache-secs = 7 # seconds\nno-cache-pause\nvolume=\"42\"\nhr-seek=always\n\
             load-scripts=yes\ninclude=external.conf\nvo=gpu\nlog-file=private\nhttp-header-fields=secret\n\
             volume=999\ncache=unknown\nnetwork-timeout=NaN\n[animation]\nvolume=54\n[default]\nsws-fast\n"
        ).unwrap();
        assert_eq!(skipped, 10);
        assert_eq!(
            tuning.as_conf(),
            "cache-pause=no\ncache-secs=7\nhr-seek=always\nsws-fast=yes\nvolume=42\n"
        );
        let (again, skipped) = Tuning::parse(&tuning.as_conf()).unwrap();
        assert_eq!(skipped, 0);
        assert_eq!(again.as_conf(), tuning.as_conf());
    }
}
