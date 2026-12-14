use stremio_core::{
    Model,
    constants::{
        CONTENT_SETTINGS_STORAGE_KEY, DISMISSED_EVENTS_STORAGE_KEY, LIBRARY_RECENT_STORAGE_KEY,
        LIBRARY_STORAGE_KEY, NOTIFICATIONS_STORAGE_KEY, PROFILE_STORAGE_KEY,
        REMOTE_CONFIG_STORAGE_KEY, SCHEMA_VERSION, SCHEMA_VERSION_STORAGE_KEY,
        SEARCH_HISTORY_STORAGE_KEY, STREAM_PRESETS_STORAGE_KEY, STREAMING_SERVER_URLS_STORAGE_KEY,
        STREAMS_STORAGE_KEY,
    },
    models::{
        addon_details::AddonDetails,
        calendar::Calendar,
        catalog_with_filters::CatalogWithFilters,
        catalogs_with_extra::CatalogsWithExtra,
        continue_watching_preview::ContinueWatchingPreview,
        ctx::Ctx,
        data_export::DataExport,
        installed_addons_with_filters::InstalledAddonsWithFilters,
        library_with_filters::{ContinueWatchingFilter, LibraryWithFilters, NotRemovedFilter},
        link::Link,
        live_tv_continue_watching::LiveTvContinueWatching,
        live_tv_guide::LiveTvGuide,
        meta_details::MetaDetails,
        player::Player,
        profiles_manager::ProfilesManager,
        streaming_server::StreamingServer,
    },
    runtime::{Effects, Env, EnvError},
    types::{
        addon::Descriptor, api::LinkAuthKey, content_settings::ContentSettingsBucket,
        events::DismissedEventsBucket, library::LibraryBucket, notifications::NotificationsBucket,
        resource::MetaItemPreview, search_history::SearchHistoryBucket,
        server_urls::ServerUrlsBucket, stream_presets::StreamPresetsBucket, streams::StreamsBucket,
    },
};

use super::platform::Desktop;

#[derive(Model, Clone)]
#[model(Desktop)]
pub(crate) struct Models {
    pub ctx: Ctx,
    pub link: Link<LinkAuthKey>,
    pub export: DataExport,
    pub resume: ContinueWatchingPreview,
    pub board: CatalogsWithExtra,
    pub discover: CatalogWithFilters<MetaItemPreview>,
    pub library: LibraryWithFilters<NotRemovedFilter>,
    pub watching: LibraryWithFilters<ContinueWatchingFilter>,
    pub calendar: Calendar,
    pub guide: LiveTvGuide,
    pub live_resume: LiveTvContinueWatching,
    pub search: CatalogsWithExtra,
    pub details: MetaDetails,
    pub remote: CatalogWithFilters<Descriptor>,
    pub installed: InstalledAddonsWithFilters,
    pub addon: AddonDetails,
    pub server: StreamingServer,
    pub player: Player,
    pub profiles: ProfilesManager,
}

impl Models {
    pub(super) async fn restore() -> Result<(Self, Effects), EnvError> {
        if Desktop::get_storage::<u32>(SCHEMA_VERSION_STORAGE_KEY)
            .await?
            .is_some()
        {
            Desktop::migrate_storage_schema().await?;
        } else {
            Desktop::set_storage(SCHEMA_VERSION_STORAGE_KEY, Some(&SCHEMA_VERSION)).await?;
        }
        let saved = Desktop::get_storage::<super::drafts::SavedProfile>(PROFILE_STORAGE_KEY)
            .await?
            .unwrap_or_default();
        let profile = saved.profile;
        if profile.auth.is_some() {
            super::storage::store().drafts.restore(saved.pending);
        }
        let uid = profile.uid();
        let mut library = LibraryBucket::new(uid.clone(), Vec::new());
        for key in [LIBRARY_RECENT_STORAGE_KEY, LIBRARY_STORAGE_KEY] {
            if let Some(saved) = Desktop::get_storage(key).await? {
                library.merge_bucket(saved);
            }
        }

        let (streams, content, presets, servers, notifications, history, dismissed, config) = tokio::try_join!(
            Desktop::get_storage::<StreamsBucket>(STREAMS_STORAGE_KEY),
            Desktop::get_storage::<ContentSettingsBucket>(CONTENT_SETTINGS_STORAGE_KEY),
            Desktop::get_storage::<StreamPresetsBucket>(STREAM_PRESETS_STORAGE_KEY),
            Desktop::get_storage::<ServerUrlsBucket>(STREAMING_SERVER_URLS_STORAGE_KEY),
            Desktop::get_storage::<NotificationsBucket>(NOTIFICATIONS_STORAGE_KEY),
            Desktop::get_storage::<SearchHistoryBucket>(SEARCH_HISTORY_STORAGE_KEY),
            Desktop::get_storage::<DismissedEventsBucket>(DISMISSED_EVENTS_STORAGE_KEY),
            Desktop::get_storage(REMOTE_CONFIG_STORAGE_KEY),
        )?;
        // A crash during logout must not attach the previous user's buckets to a guest.
        let ctx = Ctx::new(
            profile,
            library,
            streams
                .filter(|b| b.uid == uid)
                .unwrap_or_else(|| StreamsBucket::new(uid.clone())),
            content
                .filter(|b| b.uid == uid)
                .unwrap_or_else(|| ContentSettingsBucket::new(uid.clone())),
            presets
                .filter(|b| b.uid == uid)
                .unwrap_or_else(|| StreamPresetsBucket::new(uid.clone())),
            servers
                .filter(|b| b.uid == uid)
                .unwrap_or_else(|| ServerUrlsBucket::new::<Desktop>(uid.clone())),
            notifications
                .filter(|b| b.uid == uid)
                .unwrap_or_else(|| NotificationsBucket::new::<Desktop>(uid.clone(), vec![])),
            history
                .filter(|b| b.uid == uid)
                .unwrap_or_else(|| SearchHistoryBucket::new(uid.clone())),
            dismissed
                .filter(|b| b.uid == uid)
                .unwrap_or_else(|| DismissedEventsBucket::new(uid)),
        )
        .with_remote_config::<Desktop>(config);

        let (resume, effects) = ContinueWatchingPreview::new(&ctx.library, &ctx.notifications);
        let (discover, discover_init) = CatalogWithFilters::new(&ctx.profile);
        let (library, library_init) = LibraryWithFilters::new(&ctx.library, &ctx.notifications);
        let (watching, watching_init) = LibraryWithFilters::new(&ctx.library, &ctx.notifications);
        let (remote, remote_init) = CatalogWithFilters::new(&ctx.profile);
        let (installed, installed_init) = InstalledAddonsWithFilters::new(&ctx.profile);
        let (server, server_init) = StreamingServer::new::<Desktop>(&ctx.profile);
        let (profiles, profiles_init) = ProfilesManager::new();
        Ok((
            Self {
                ctx,
                resume,
                discover,
                library,
                watching,
                remote,
                installed,
                server,
                profiles,
                link: Default::default(),
                export: Default::default(),
                board: Default::default(),
                calendar: Default::default(),
                guide: Default::default(),
                live_resume: Default::default(),
                search: Default::default(),
                details: Default::default(),
                addon: Default::default(),
                player: Default::default(),
            },
            effects
                .join(discover_init)
                .join(library_init)
                .join(watching_init)
                .join(remote_init)
                .join(installed_init)
                .join(server_init)
                .join(profiles_init),
        ))
    }
}
