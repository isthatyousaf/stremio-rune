//! Only files explicitly delivered by the desktop may be added to a local queue.
//! Add-on links must never be a way to ask mpv to open an arbitrary local path.
use super::{Playing, selection};
use crate::{State, engine::Models};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};
use stremio_core::types::resource::{Stream, StreamSource};
use url::Url;

#[derive(Clone)]
pub(crate) struct LocalQueue {
    pub items: Arc<[FileItem]>,
    pub current: usize,
}

pub(crate) struct FileItem {
    pub title: String,
    url: Url,
    pub(super) subtitle: Option<PathBuf>,
}

fn caption<'a>(video: &Path, subtitles: &'a [PathBuf], single: bool) -> Option<&'a PathBuf> {
    if single && subtitles.len() == 1 {
        return subtitles.first();
    }
    let stem = video.file_stem()?.to_str()?;
    // Match "Episode.mkv" with either "Episode.srt" or "Episode.en.srt".
    let find = |exact| {
        subtitles.iter().find(|sub| {
            sub.parent() == video.parent()
                && sub.file_stem().and_then(|s| s.to_str()).is_some_and(|s| {
                    if exact {
                        s == stem
                    } else {
                        s.strip_prefix(stem)
                            .is_some_and(|tail| tail.starts_with('.'))
                    }
                })
        })
    };
    find(true).or_else(|| find(false))
}

impl LocalQueue {
    pub(super) fn one(url: Url, title: String) -> Self {
        Self {
            items: Arc::from([FileItem {
                url,
                title,
                subtitle: None,
            }]),
            current: 0,
        }
    }

    pub fn multiple(&self) -> bool {
        self.items.len() > 1
    }
    pub(super) fn item(&self) -> &FileItem {
        &self.items[self.current]
    }
    pub(super) fn needs_builtin_player(&self) -> bool {
        self.multiple() || self.item().subtitle.is_some()
    }
    pub(super) fn matches(&self, url: &Url) -> bool {
        self.item().url == *url && url.to_file_path().is_ok()
    }
}

impl Playing {
    pub(crate) fn local_path(&self) -> Option<PathBuf> {
        self.local.as_ref()?.item().url.to_file_path().ok()
    }

    pub fn queue(&self) -> Option<&LocalQueue> {
        self.local.as_ref().filter(|q| q.multiple())
    }

    pub fn next_title<'a>(&'a self, m: &'a Models) -> Option<&'a str> {
        match &self.local {
            Some(q) => q.items.get(q.current + 1).map(|i| i.title.as_str()),
            None => m.player.next_video.as_ref().map(|v| v.title.as_str()),
        }
    }
}

impl State {
    pub(crate) fn play_files(&mut self, videos: &[PathBuf], subtitles: &[PathBuf]) {
        let items: Arc<[_]> = videos
            .iter()
            .filter_map(|path| {
                let url = Url::from_file_path(path).ok()?;
                let title = path.file_name()?.to_string_lossy().into_owned();
                let subtitle = caption(path, subtitles, videos.len() == 1).cloned();
                Some(FileItem {
                    title,
                    url,
                    subtitle,
                })
            })
            .collect();
        if items.is_empty() {
            self.tell("Could not open the selected files.");
            return;
        }
        self.play_local(LocalQueue { items, current: 0 }, super::Transition::Fresh);
    }

    fn play_local(&mut self, queue: LocalQueue, transition: super::Transition) {
        let item = queue.item();
        let stream = Stream {
            source: StreamSource::Url {
                url: item.url.clone(),
            },
            ..Default::default()
        };
        self.start_player(
            selection(stream, None, None),
            item.title.clone(),
            Some(queue),
            transition,
        );
    }

    pub(crate) fn queued_video(&mut self, index: usize) {
        let Some(mut q) = self.playing.as_ref().and_then(Playing::queue).cloned() else {
            return;
        };
        if index >= q.items.len() {
            return;
        }
        if q.current == index {
            if let Some(p) = self.playing.as_mut() {
                p.drawer = false;
                p.reveal();
            }
            return;
        }
        q.current = index;
        self.play_local(q, super::Transition::Queue);
    }

    pub(crate) fn previous_video(&mut self) {
        let Some(p) = &mut self.playing else {
            return;
        };
        if let Some(index) = p.queue().and_then(|q| q.current.checked_sub(1)) {
            self.queued_video(index);
        } else {
            p.seek(0.);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn captions_use_only_selected_siblings_and_prefer_exact_matches() {
        let videos = [
            Path::new("/show/Part 1.mkv"),
            Path::new("/show/Part 10.mp4"),
        ];
        let subs = [
            PathBuf::from("/show/Part 10.en.srt"),
            PathBuf::from("/other/Part 1.srt"),
            PathBuf::from("/show/Part 10.vtt"),
        ];
        assert_eq!(caption(videos[0], &subs, false), None);
        assert_eq!(caption(videos[1], &subs, false), Some(&subs[2]));
        assert_eq!(caption(videos[1], &subs[..1], false), Some(&subs[0]));
        assert_eq!(caption(videos[0], &subs[1..2], true), Some(&subs[1]));
    }
}
