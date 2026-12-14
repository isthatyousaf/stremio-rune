//! External players get an anonymous M3U file through stdin. Configured
//! stream URLs do not appear in process listings or in a named playlist.
use crate::{State, engine::IO};
use rune::{FileDialogOptions, Tx};
use std::{
    io::{self, Seek, Write},
    path::Path,
    process::{Command, Stdio},
};
use url::Url;

fn playlist(url: &Url) -> String {
    format!("#EXTM3U\n{}\n", url.as_str())
}

fn player(
    kind: &str,
    url: &Url,
    position: Option<f64>,
    use_mpv_config: bool,
) -> io::Result<Command> {
    let mut input = tempfile::tempfile()?;
    input.write_all(playlist(url).as_bytes())?;
    input.rewind()?;
    let mut command = match kind {
        "mpv" => {
            let mut cmd = Command::new("mpv");
            if !use_mpv_config {
                cmd.args([
                    "--no-config",
                    "--no-ytdl",
                    "--no-autoload-files",
                    "--load-scripts=no",
                ]);
            }
            cmd.args([
                "--no-terminal",
                "--load-unsafe-playlists=no",
                "--playlist=/dev/stdin",
            ]);
            if let Some(t) = position {
                cmd.arg(format!("--start={t}"));
            }
            cmd
        }
        "vlc" => {
            let mut cmd = Command::new("vlc");
            cmd.args([
                "--ignore-config",
                "--no-media-library",
                "--no-one-instance",
                "--no-qt-recentplay",
                "--no-metadata-network-access",
                "--play-and-exit",
            ]);
            if let Some(t) = position {
                cmd.arg(format!("--start-time={t}"));
            }
            cmd.arg("file:///dev/stdin");
            cmd
        }
        _ => return Err(io::ErrorKind::Unsupported.into()),
    };
    command
        .stdin(Stdio::from(input))
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    Ok(command)
}

fn save(path: &Path, url: &Url) -> io::Result<()> {
    let mut tmp =
        tempfile::NamedTempFile::new_in(path.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
    tmp.write_all(playlist(url).as_bytes())?;
    tmp.as_file().sync_all()?;
    tmp.persist_noclobber(path).map_err(|e| e.error)?;
    Ok(())
}

impl State {
    pub(crate) fn use_external_player(
        &mut self,
        kind: &str,
        url: &Url,
        position: Option<f64>,
    ) -> bool {
        if kind == "m3u" {
            self.playlist = Some(url.clone());
            (self.wake)();
            return true;
        }
        if !matches!(kind, "vlc" | "mpv") || rune::is_headless() {
            return false;
        }
        let Ok(mut child) = player(kind, url, position, self.device.external_mpv_config)
            .and_then(|mut cmd| cmd.spawn())
        else {
            self.tell("Could not launch the external player. Using the built-in player.");
            return false;
        };
        IO.spawn_blocking(move || {
            let _ = child.wait();
        });
        self.close_player();
        self.tell(format!("Opened in {kind}"));
        true
    }

    pub(crate) fn save_playlist(&mut self, tx: &mut Tx) {
        let Some(url) = self.playlist.take() else {
            return;
        };
        let options = FileDialogOptions {
            title: "Save playlist containing the full stream URL".into(),
            file_name: Some("stream.m3u8".into()),
            ..Default::default()
        }
        .filter("M3U playlist", &["m3u8", "m3u"]);
        tx.save_file(options, move |s: &mut State, answer, _| match answer {
            Ok(Some(path)) => match save(&path, &url) {
                Ok(()) => s.tell("Playlist saved"),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    s.tell("The file already exists. Choose a new name.")
                }
                Err(_) => s.tell("Could not save the playlist."),
            },
            Ok(None) => {}
            Err(_) => s.tell("Cannot open the file dialog."),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn export_keeps_the_url_private_and_never_overwrites_a_file() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("one.m3u8");
        let url = Url::parse("https://example.invalid/one/video.mp4?key=private&lang=eng").unwrap();
        save(&path, &url).unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap().lines().nth(1),
            Some(url.as_str())
        );
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o077,
            0
        );
        assert_eq!(
            save(&path, &url).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        for kind in ["mpv", "vlc"] {
            let command = player(kind, &url, Some(7.), false).unwrap();
            assert!(
                command
                    .get_args()
                    .all(|arg| !arg.to_string_lossy().contains("private"))
            );
        }
        assert!(player("other", &url, None, false).is_err());
        let isolated = player("mpv", &url, None, false).unwrap();
        assert!(isolated.get_args().any(|a| a == "--no-config"));
        let personal = player("mpv", &url, None, true).unwrap();
        assert!(
            !personal
                .get_args()
                .any(|a| a == "--no-config" || a == "--load-scripts=no")
        );
        assert!(
            personal
                .get_args()
                .any(|a| a == "--load-unsafe-playlists=no")
        );
    }
}
