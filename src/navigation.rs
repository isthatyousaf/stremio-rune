use stremio_core::{
    models::{
        catalog_with_filters, catalogs_with_extra, installed_addons_with_filters as installed,
        library_with_filters::{self, LibraryRequest},
        meta_details,
    },
    runtime::msg::{Action, ActionCatalogsWithExtra, ActionLoad},
    types::{
        addon::{ExtraValue, ResourcePath, ResourceRequest},
        resource::MetaItemPreview,
    },
};

use crate::{State, engine::Field};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Page {
    Board,
    Discover,
    Library,
    Continue,
    Calendar,
    Addons,
    Settings(Option<crate::ui::settings::Tab>),
    Search(String),
    Details {
        kind: String,
        id: String,
        video: Option<String>,
    },
    Downloads,
    Profiles,
    Login,
}

impl Page {
    pub(crate) fn details(kind: &str, id: &str, video: Option<&str>) -> Self {
        Self::Details {
            kind: kind.into(),
            id: id.into(),
            video: video.map(String::from),
        }
    }

    pub(crate) fn title(item: &MetaItemPreview) -> Self {
        Self::details(
            &item.r#type,
            &item.id,
            item.behavior_hints.default_video_id.as_deref(),
        )
    }

    pub(crate) fn label(&self) -> &'static str {
        match self {
            Self::Board => "Board",
            Self::Discover => "Discover",
            Self::Library => "Library",
            Self::Continue => "Continue Watching",
            Self::Calendar => "Calendar",
            Self::Addons => "Addons",
            Self::Settings(_) => "Settings",
            Self::Search(_) => "Search",
            Self::Details { .. } => "Details",
            Self::Downloads => "Downloads",
            Self::Profiles => "Profiles",
            Self::Login => "Log in",
        }
    }
}

fn remember(stack: &mut Vec<Page>, current: &Page) {
    const LIMIT: usize = 64;
    if stack.len() >= LIMIT {
        stack.drain(..=stack.len() - LIMIT);
    }
    stack.push(current.clone());
}

impl State {
    pub(crate) fn go(&mut self, page: Page) {
        if self.session.locked || self.account.waiting {
            return;
        }
        if self.page != page {
            self.forward.clear();
            remember(&mut self.history, &self.page);
        }
        self.show(page);
    }

    pub(crate) fn back(&mut self) {
        if self.account.provider.take().is_some() {
            return;
        }
        if self.menu.take().is_some() {
            return;
        }
        if self.playing.is_some() {
            self.close_player();
            return;
        }
        if self.account.waiting {
            return;
        }
        if self.page == Page::Profiles && self.account.switch_to.is_some() {
            self.account = Default::default();
            return;
        }
        if self.session.locked {
            return;
        }
        if matches!(
            self.page,
            Page::Settings(Some(crate::ui::settings::Tab::Profiles))
        ) && self.exit_profile_tools()
        {
            return;
        }
        if self.page == Page::Addons && self.close_addon_overlay() {
            return;
        }
        if self.page != Page::Board || !self.history.is_empty() {
            remember(&mut self.forward, &self.page);
        }
        // A direct episode link did not visit the series page. Back must
        // still reach the episode list, including on a compact desktop.
        let page = self
            .episode_list()
            .filter(|page| self.history.last() != Some(page))
            .or_else(|| self.history.pop())
            .unwrap_or(Page::Board);
        self.show(page);
    }

    fn episode_list(&self) -> Option<Page> {
        let Page::Details {
            kind,
            id,
            video: Some(video),
        } = &self.page
        else {
            return None;
        };
        let model = self.core.read();
        let item = model
            .details
            .meta_items
            .iter()
            .find_map(|m| m.content.as_ref()?.ready())?;
        (item.preview.behavior_hints.default_video_id.is_none()
            && !item.is_live()
            && !item.videos.is_empty()
            && (kind == "series" || item.videos.iter().any(|v| &v.id == video)))
        .then(|| Page::details(kind, id, None))
    }

    pub(crate) fn forward(&mut self) {
        if let Some(page) = self.forward.pop() {
            remember(&mut self.history, &self.page);
            self.show(page);
        }
    }

    pub(crate) fn home(&mut self) {
        self.forward.clear();
        self.history.clear();
        self.show(Page::Board);
    }

    pub(crate) fn show(&mut self, page: Page) {
        if self.session.locked && page != Page::Profiles {
            return;
        }
        self.cancel_provider();
        self.cancel_service_playback();
        // Retry and F5 reload the same episode. Keep its volume, mute
        // setting and output destination until the user leaves the picker.
        if self.page != page {
            self.choosing_stream = None;
        }
        if self.playing.is_some() {
            self.close_player();
        }
        if matches!(self.page, Page::Login | Page::Profiles) {
            self.close_link();
            self.account = Default::default();
        }
        self.menu = None;
        if self.page == Page::Addons {
            self.addons = Default::default();
            self.core.send(Field::Addon, Action::Unload);
        }
        if !matches!((&self.page,&page),(Page::Details{id:a,..},Page::Details{id:b,..}) if a==b) {
            self.season = None;
        }
        self.source = None;
        self.description_expanded = false;
        if matches!(self.page, Page::Settings(_)) {
            if self.page == Page::Settings(Some(crate::ui::settings::Tab::Profiles)) {
                self.core.send(Field::Addon, Action::Unload);
            }
            self.settings.clear_search();
        }
        self.input.clear();
        self.suggestions = Default::default();
        self.search.replace_text(match &page {
            Page::Search(q) => q.as_str(),
            _ => "",
        });
        self.page = page;
        match &self.page {
            Page::Board => {
                if !self.core.read().live_resume.active {
                    self.core
                        .load(Field::LiveResume, ActionLoad::LiveTvContinueWatching);
                }
                if self.core.read().board.selected.is_none() {
                    self.catalogs(None);
                }
            }
            Page::Search(query) if query.is_empty() => {
                self.core.send(Field::Search, Action::Unload)
            }
            Page::Search(query) => self.catalogs(Some(query)),
            Page::Discover => {
                if self.core.read().discover.selected.is_none() {
                    self.discover(None);
                }
            }
            Page::Library | Page::Continue => {
                let request = {
                    let m = self.core.read();
                    if self.page == Page::Library {
                        m.library.selected.clone()
                    } else {
                        m.watching.selected.clone()
                    }
                };
                self.library(
                    request
                        .map(|s| s.request)
                        .unwrap_or_else(|| LibraryRequest {
                            r#type: None,
                            sort: Default::default(),
                            page: Default::default(),
                        }),
                );
            }
            Page::Calendar => {
                self.selected = 0;
                self.core.load(Field::Calendar, ActionLoad::Calendar(None));
            }
            Page::Addons => {
                self.core.load(
                    Field::Installed,
                    ActionLoad::InstalledAddonsWithFilters(installed::Selected {
                        request: installed::InstalledAddonsRequest { r#type: None },
                    }),
                );
                self.core
                    .load(Field::Remote, ActionLoad::CatalogWithFilters(None));
            }
            Page::Details { kind, id, video } => {
                self.episode_picker = crate::ui::EpisodePicker::new(id, video.as_deref());
                self.core.load(
                    Field::Details,
                    ActionLoad::MetaDetails(meta_details::Selected {
                        meta_path: ResourcePath::without_extra("meta", kind, id),
                        stream_path: video
                            .as_ref()
                            .map(|video| ResourcePath::without_extra("stream", kind, video)),
                        guess_stream: true,
                    }),
                );
            }
            Page::Profiles => self
                .core
                .load(Field::Profiles, ActionLoad::ProfilesManager(None)),
            Page::Settings(Some(crate::ui::settings::Tab::Profiles)) => self
                .core
                .load(Field::Profiles, ActionLoad::ProfilesManager(None)),
            Page::Settings(_) | Page::Downloads | Page::Login => {}
        }
    }

    pub(crate) fn refresh(&mut self) {
        self.art.retry();
        self.core.sync();
        self.core.send(
            Field::Server,
            Action::StreamingServer(stremio_core::runtime::msg::ActionStreamingServer::Reload),
        );
        match &self.page {
            Page::Board => self.core.send(Field::Board, Action::Unload),
            Page::Discover => {
                let selection = self.core.read().discover.selected.clone();
                self.core.send(Field::Discover, Action::Unload);
                self.discover(selection.map(|s| s.request));
                return;
            }
            Page::Details { .. } => self.core.send(Field::Details, Action::Unload),
            Page::Search(_) => self.core.send(Field::Search, Action::Unload),
            _ => {}
        }
        self.show(self.page.clone());
    }

    fn catalogs(&self, query: Option<&String>) {
        let field = || {
            if query.is_some() {
                Field::Search
            } else {
                Field::Board
            }
        };
        let extra = query
            .map(|value| ExtraValue {
                name: "search".into(),
                value: value.clone(),
            })
            .into_iter()
            .collect();
        self.core.load(
            field(),
            ActionLoad::CatalogsWithExtra(catalogs_with_extra::Selected {
                r#type: None,
                extra,
            }),
        );
        self.core.send(
            field(),
            Action::CatalogsWithExtra(ActionCatalogsWithExtra::LoadRange(0..5)),
        );
    }

    pub(crate) fn discover(&mut self, request: Option<ResourceRequest>) {
        self.selected = 0;
        self.core.load(
            Field::Discover,
            ActionLoad::CatalogWithFiltersSelection(
                request.map(|request| catalog_with_filters::Selected { request }),
            ),
        );
        let guide = self
            .core
            .read()
            .discover
            .selectable
            .catalogs
            .iter()
            .find(|c| c.selected && c.is_epg_guide)
            .map(|c| c.request.clone());
        if let Some(request) = guide {
            self.guide(request, None);
        } else {
            self.core.send(Field::Guide, Action::Unload);
        }
    }

    pub(crate) fn library(&self, request: LibraryRequest) {
        let field = if self.page == Page::Continue {
            Field::Watching
        } else {
            Field::Library
        };
        self.core.load(
            field,
            ActionLoad::LibraryWithFilters(library_with_filters::Selected { request }),
        );
    }

    pub(crate) fn submit_search(&mut self) {
        let query = self.search.text.trim().to_string();
        if query.contains("://") || query.starts_with("magnet:") {
            self.search.clear();
            self.suggestions = Default::default();
        }
        self.open_link(&query);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn back_and_forward_keep_only_the_newest_pages() {
        let mut history = Vec::new();
        let mut forward = Vec::new();
        for i in 0..130 {
            remember(&mut history, &Page::Search(i.to_string()));
        }
        assert_eq!(history.len(), 64);
        assert_eq!(history.first(), Some(&Page::Search("66".into())));
        while let Some(page) = history.pop() {
            remember(&mut forward, &page);
        }
        // Back from a direct link can add a page to Forward without
        // removing an entry from the other stack.
        remember(&mut forward, &Page::details("series", "show", None));
        assert_eq!(forward.len(), 64);
        assert_eq!(forward.first(), Some(&Page::Search("128".into())));
    }
}
