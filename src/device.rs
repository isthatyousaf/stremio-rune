//! Linux preferences kept outside the synced Stremio profile.
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    sync::mpsc,
};

use rune::{FileDialogOptions, Tx};
use rune_playback::Tuning;
use stremio_core::types::profile::Profile;
use tempfile::NamedTempFile;

use crate::{
    State,
    engine::{IO, server::profile_dir},
};

const DISCORD: &str = "discord-application";
const TUNING: &str = "playback.conf";
const EXTERNAL_MPV: &str = "external-mpv-config";
const VIDEO_MODE: &str = "video-renderer";
const READ_ERROR: &str = "Cannot read that mpv configuration.";
const SAVE_ERROR: &str = "Cannot save desktop preferences.";
type Import = Result<(Tuning, usize), &'static str>;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) enum VideoMode {
    #[default]
    Auto,
    ToneMap,
    Copy,
    Software,
}

impl VideoMode {
    pub const ALL: [Self; 4] = [Self::Auto, Self::ToneMap, Self::Copy, Self::Software];

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Automatic (GPU)",
            Self::ToneMap => "GPU with SDR tone mapping",
            Self::Copy => "GPU with frame copy",
            Self::Software => "Software",
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::ToneMap => "tone-map",
            Self::Copy => "copy",
            Self::Software => "software",
        }
    }
}

pub(crate) struct Device {
    folder: PathBuf,
    pub tuning: Tuning,
    pub external_mpv_config: bool,
    pub video_mode: VideoMode,
    import: Option<mpsc::Receiver<Import>>,
    pub discord_id: Option<u64>,
    presence: Option<crate::discord::Session>,
}

fn application_id(raw: &str) -> Option<u64> {
    let id = raw.trim();
    if !(16..=20).contains(&id.len())
        || !id.bytes().all(|b| b.is_ascii_digit())
        || id.starts_with('0')
    {
        return None;
    }
    id.parse().ok()
}

fn parse(path: &Path) -> Import {
    const LIMIT: u64 = 128 * 1024;
    if !path.is_file() {
        return Err(READ_ERROR);
    }
    let mut text = String::new();
    File::open(path)
        .and_then(|f| f.take(LIMIT + 1).read_to_string(&mut text))
        .map_err(|_| READ_ERROR)?;
    if text.len() as u64 > LIMIT {
        return Err("Choose an mpv configuration up to 128 KiB.");
    }
    let (settings, skipped) = Tuning::parse(&text).map_err(|_| READ_ERROR)?;
    if settings.is_empty() {
        return Err("No supported playback settings found. Your settings are unchanged.");
    }
    Ok((settings, skipped))
}

impl Device {
    pub fn new(profile: &Profile) -> Self {
        Self::load(profile_dir(profile))
    }

    fn load(folder: PathBuf) -> Self {
        let (tuning, _) = parse(&folder.join(TUNING)).unwrap_or_default();
        let discord_id = fs::read_to_string(folder.join(DISCORD))
            .ok()
            .and_then(|id| application_id(&id));
        Self {
            video_mode: fs::read_to_string(folder.join(VIDEO_MODE))
                .ok()
                .and_then(|key| VideoMode::ALL.into_iter().find(|m| m.key() == key))
                .unwrap_or_default(),
            external_mpv_config: fs::read(folder.join(EXTERNAL_MPV)).is_ok_and(|v| v == b"1"),
            discord_id,
            presence: None,
            folder,
            tuning,
            import: None,
        }
    }

    fn save(&self, name: &str, contents: &str) -> io::Result<()> {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.folder)?;
        let mut file = NamedTempFile::new_in(&self.folder)?;
        file.write_all(contents.as_bytes())?;
        file.persist(self.folder.join(name))?;
        Ok(())
    }

    fn apply(&mut self, tuning: Tuning) -> Result<(), &'static str> {
        self.save(TUNING, &tuning.as_conf())
            .map_err(|_| SAVE_ERROR)?;
        self.tuning = tuning;
        Ok(())
    }

    pub fn importing(&self) -> bool {
        self.import.is_some()
    }
}

impl State {
    pub fn set_video_mode(&mut self, mode: VideoMode) {
        if self.device.save(VIDEO_MODE, mode.key()).is_ok() {
            self.device.video_mode = mode;
        } else {
            self.tell(SAVE_ERROR);
        }
    }

    pub fn pick_mpv(&self, tx: &mut Tx) {
        let folder = self.device.folder.clone();
        tx.open_file(
            FileDialogOptions::new().filter("mpv configuration", &["conf"]),
            move |s: &mut State, answer, _| {
                if folder != s.device.folder {
                    return;
                }
                match answer {
                    Ok(Some(path)) => {
                        let (send, recv) = mpsc::channel();
                        let wake = s.wake.clone();
                        s.device.import = Some(recv);
                        IO.spawn_blocking(move || {
                            let _ = send.send(parse(&path));
                            wake();
                        });
                    }
                    Ok(None) => {}
                    Err(_) => s.tell("Cannot open the desktop file picker."),
                }
            },
        );
    }

    pub fn toggle_external_mpv_config(&mut self) {
        let value = !self.device.external_mpv_config;
        if self
            .device
            .save(EXTERNAL_MPV, if value { "1" } else { "0" })
            .is_ok()
        {
            self.device.external_mpv_config = value;
        } else {
            self.tell(SAVE_ERROR);
        }
    }

    pub fn reset_mpv(&mut self) {
        self.device.import = None;
        match self.device.apply(Tuning::default()) {
            Ok(()) => self.tell("Default settings will apply to the next video."),
            Err(e) => self.tell(e),
        }
    }

    pub fn set_discord(&mut self, value: Option<String>) {
        let id = match value.as_deref().map(application_id) {
            None => None,
            Some(Some(id)) => Some(id),
            Some(None) => {
                self.tell("Enter the numeric Application ID from Discord.");
                return;
            }
        };
        self.device.presence = None;
        if self
            .device
            .save(DISCORD, &id.map(|id| id.to_string()).unwrap_or_default())
            .is_err()
        {
            self.tell(SAVE_ERROR);
            return;
        }
        self.device.discord_id = id;
        self.update_settings(|p| p.discord_rpc_enabled = id.is_some());
    }

    pub fn poll_device(&mut self) -> bool {
        if self.device.discord_id.is_some() {
            let enabled = !rune::is_headless()
                && !cfg!(test)
                && !self.session.locked
                && self.core.read().ctx.profile.settings.discord_rpc_enabled;
            crate::discord::update(
                &mut self.device.presence,
                self.device.discord_id.filter(|_| enabled),
                self.playing.as_ref(),
            );
        }
        let result = match self.device.import.as_ref().map(mpsc::Receiver::try_recv) {
            None | Some(Err(mpsc::TryRecvError::Empty)) => return false,
            Some(Ok(result)) => result,
            Some(Err(_)) => Err(READ_ERROR),
        };
        self.device.import = None;
        match result.and_then(|(tuning, skipped)| self.device.apply(tuning).map(|()| skipped)) {
            Ok(skipped) => self.tell(format!(
                "{} mpv settings apply to the next video. {skipped} lines skipped.",
                self.device.tuning.len()
            )),
            Err(e) => self.tell(e),
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_accepts_numeric_public_application_ids() {
        assert_eq!(
            application_id(" 123456789012345678 "),
            Some(123456789012345678)
        );
        for invalid in ["token", "0", "0x123456789012345678", "99999999999999999999"] {
            assert_eq!(application_id(invalid), None);
        }
    }

    #[test]
    fn renderer_preference_is_local_to_the_profile() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("one");
        let device = Device::load(folder.clone());
        assert_eq!(device.video_mode, VideoMode::Auto);
        for mode in VideoMode::ALL {
            device.save(VIDEO_MODE, mode.key()).unwrap();
            assert_eq!(Device::load(folder.clone()).video_mode, mode);
            assert_eq!(
                Device::load(root.path().join("two")).video_mode,
                VideoMode::Auto
            );
        }
        device.save(VIDEO_MODE, "unrecognized").unwrap();
        assert_eq!(Device::load(folder).video_mode, VideoMode::Auto);
    }

    #[test]
    fn imports_only_playback_settings_for_this_profile() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("media.conf");
        fs::write(&path, "load-scripts=yes\nvolume=22\ninclude=private.conf\n").unwrap();
        let folder = root.path().join("one");
        let mut device = Device::load(folder.clone());
        let (options, skipped) = parse(&path).unwrap();
        assert_eq!(skipped, 2);
        device.apply(options).unwrap();
        assert_eq!(
            fs::read_to_string(folder.join(TUNING)).unwrap(),
            "volume=22\n"
        );
        fs::write(&path, "script=other.lua").unwrap();
        assert!(parse(&path).is_err());
        assert_eq!(Device::load(folder.clone()).tuning.len(), 1);
        assert!(!device.external_mpv_config);
        device.save(EXTERNAL_MPV, "1").unwrap();
        assert!(Device::load(folder.clone()).external_mpv_config);
        assert!(!Device::load(root.path().join("two")).external_mpv_config);
        assert!(Device::load(root.path().join("two")).tuning.is_empty());
        device.apply(Tuning::default()).unwrap();
        assert!(Device::load(folder).tuning.is_empty());
    }
}
