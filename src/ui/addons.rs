//! The add-ons page: installed and remote catalogs, add by URL, and the manifest preview that
//! confirms every install, upgrade and uninstall.
mod view;

use rune::TextEdit;
use stremio_core::{
    constants::{ADDON_LEGACY_PATH, ADDON_MANIFEST_PATH},
    models::{addon_details, catalog_with_filters, installed_addons_with_filters as installed},
    runtime::msg::{Action, ActionCatalogWithFilters, ActionCtx, ActionLoad},
    types::{
        addon::{Descriptor, Manifest, ResourceRequest},
        profile::{Auth, Profile},
    },
};
use url::Url;

use crate::{
    Page, State,
    engine::{Desktop, Field, Models},
};

#[derive(Default)]
pub(crate) struct Addons {
    query: TextEdit,
    url: TextEdit,
    overlay: Option<Overlay>,
}

enum Overlay {
    Add { error: Option<String> },
    Filters,
    Share(Box<Descriptor>),
    Details { all_profiles: bool, trusted: bool },
}

/// What the details dialog may do with the addon it previews, from the upstream rules.
#[derive(Debug, Default, PartialEq, Eq)]
struct Permits {
    install: bool,
    uninstall: bool,
    upgrade: bool,
    configure: bool,
    needs_trust: bool,
    protected: bool,
}

fn permits(local: Option<&Descriptor>, remote: Option<&Descriptor>) -> Permits {
    let can_install = remote.is_some_and(|r| {
        !r.manifest.behavior_hints.configuration_required
            && addon_link(r.transport_url.as_str()).as_ref() == Some(&r.transport_url)
    });
    let upgrade = match (local, remote) {
        (Some(l), Some(r)) => {
            can_install
                && l.transport_url == r.transport_url
                && !l.flags.protected
                && !r.flags.protected
                && l.manifest.id == r.manifest.id
                && l.manifest.version <= r.manifest.version
                && l.manifest != r.manifest
        }
        _ => false,
    };
    let needs_trust = can_install
        && remote.is_some_and(|r| receives_watch_activity(&r.manifest))
        && match local {
            None => true,
            Some(l) => upgrade && !receives_watch_activity(&l.manifest),
        };
    let protected = local.is_some_and(|l| l.flags.protected);
    Permits {
        install: local.is_none() && can_install,
        uninstall: local.is_some() && !protected,
        upgrade,
        configure: remote.is_some_and(|r| r.manifest.behavior_hints.configurable),
        needs_trust,
        protected,
    }
}

pub(super) fn receives_watch_activity(manifest: &Manifest) -> bool {
    manifest
        .resources
        .iter()
        .any(|r| matches!(r.name(), "player" | "library"))
}

/// Accepts the links Stremio shares: `http(s)` and `stremio://`, which means `https://`.
pub(super) fn addon_link(input: &str) -> Option<Url> {
    let input = input.trim();
    let input = match input.get(..10) {
        Some(scheme) if scheme.eq_ignore_ascii_case("stremio://") => {
            format!("https://{}", &input[10..])
        }
        _ => input.to_owned(),
    };
    let mut url = Url::parse(&input).ok()?;
    let path = url.path().trim_end_matches('/');
    if !matches!(url.scheme(), "http" | "https")
        || !url.has_host()
        || !(path.ends_with(ADDON_MANIFEST_PATH) || path.ends_with(ADDON_LEGACY_PATH))
    {
        return None;
    }
    if url.path() != path {
        let canonical = path.to_owned();
        url.set_path(&canonical);
    }
    url.set_fragment(None);
    Some(url)
}

/// The address without what a configured addon keeps in its path or query (tokens, keys).
pub(super) fn redact(url: &Url) -> String {
    let mut shown = format!("{}://{}", url.scheme(), url.host_str().unwrap_or_default());
    if let Some(port) = url.port() {
        shown += &format!(":{port}");
    }
    let plain = url.query().is_none() && url.fragment().is_none();
    shown += match url.path() {
        "/manifest.json" if plain => "/manifest.json",
        path if path.ends_with("/manifest.json") => "/…/manifest.json",
        "/" | "" if plain => "",
        _ => "/…",
    };
    shown
}

fn configure_link(url: &Url) -> String {
    url.as_str().replacen("manifest.json", "configure", 1)
}

fn joined(types: &[String]) -> String {
    match types {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} & {}", rest.join(", "), last),
    }
}

fn type_label(kind: &str) -> String {
    match kind {
        "movie" => "Movie".into(),
        "series" => "Series".into(),
        "tv" => "TV channel".into(),
        "channel" => "Channel".into(),
        "other" => "Other".into(),
        _ => super::capitalized(kind),
    }
}

fn catalog_label(name: &str) -> String {
    match name.to_uppercase().as_str() {
        "OFFICIAL" => "Official Addons".into(),
        "COMMUNITY" => "Community Addons".into(),
        "INSTALLED" => "Installed".into(),
        "MY" => "My Addons".into(),
        "SECONDARY" => "Secondary Addons".into(),
        "REPOS" => "Addon collections".into(),
        _ => name.to_owned(),
    }
}

fn matches_query(addon: &Descriptor, query: &str) -> bool {
    let query = query.trim().to_lowercase();
    query.is_empty()
        || addon.manifest.name.to_lowercase().contains(&query)
        || addon
            .manifest
            .description
            .as_ref()
            .is_some_and(|d| d.to_lowercase().contains(&query))
}

/// Core's own rule: a profile of a premium account may be barred from managing addons.
pub(crate) fn can_manage(profile: &Profile) -> bool {
    let Some(Auth { user, .. }) = &profile.auth else {
        return true;
    };
    user.premium_prefs
        .as_ref()
        .and_then(|p| p.user_profiles.as_ref())
        .and_then(|map| map.get(&user.id.0))
        .and_then(|p| p.can_manage_addons)
        .unwrap_or(true)
}

/// "Apply to all profiles" is for the main profile of an account that has several.
fn all_profiles_available(m: &Models) -> bool {
    let profile = &m.ctx.profile;
    let Some(Auth { user, .. }) = &profile.auth else {
        return false;
    };
    let profiles = user
        .premium_prefs
        .as_ref()
        .and_then(|p| p.user_profiles.as_ref())
        .map_or(0, |p| p.len())
        .max(m.profiles.profiles.len());
    user.is_master_account() && profile.has_feature::<Desktop>(|f| f.profiles > 1) && profiles > 1
}

impl State {
    /// Opens the manifest preview for a pasted or linked addon address.
    pub(crate) fn addon_url(&mut self, url: &str) {
        if !can_manage(&self.core.read().ctx.profile) {
            self.go(Page::Addons);
            return;
        }
        let Some(url) = addon_link(url) else {
            self.tell("This is not a valid addon URL.");
            return;
        };
        if self.page != Page::Addons {
            self.go(Page::Addons);
        }
        self.open_addon(url);
    }

    /// Back and Escape close the open dialog first.
    pub(crate) fn close_addon_overlay(&mut self) -> bool {
        self.addons.url.clear();
        match self.addons.overlay.take() {
            Some(Overlay::Details { .. }) => {
                self.core.send(Field::Addon, Action::Unload);
                true
            }
            Some(_) => true,
            None => false,
        }
    }

    fn open_addon(&mut self, transport_url: Url) {
        let installed = self
            .core
            .read()
            .ctx
            .profile
            .addons
            .iter()
            .any(|a| a.transport_url == transport_url);
        // Preserve the exact address when removing a previously installed, invalid URL.
        let transport_url = if installed {
            transport_url
        } else if let Some(link) = addon_link(transport_url.as_str()) {
            link
        } else {
            self.tell("Enter a valid addon URL ending in /manifest.json or /stremio/v1.");
            return;
        };
        self.menu = None;
        self.addons.url.clear();
        self.addons.overlay = Some(Overlay::Details {
            all_profiles: false,
            trusted: false,
        });
        self.core.load(
            Field::Addon,
            ActionLoad::AddonDetails(addon_details::Selected { transport_url }),
        );
    }

    fn submit_addon_url(&mut self) {
        match addon_link(&self.addons.url.text) {
            Some(url) => self.open_addon(url),
            None => {
                self.addons.overlay = Some(Overlay::Add {
                    error: Some(
                        "Enter a valid addon URL ending in /manifest.json or /stremio/v1.".into(),
                    ),
                })
            }
        }
    }

    pub(crate) fn show_installed(&mut self, kind: Option<String>) {
        self.addons.query.clear();
        self.core.load(
            Field::Installed,
            ActionLoad::InstalledAddonsWithFilters(installed::Selected {
                request: installed::InstalledAddonsRequest { r#type: kind },
            }),
        );
        self.core.send(Field::Remote, Action::Unload);
    }

    pub(crate) fn show_remote(&mut self, request: ResourceRequest) {
        self.addons.query.clear();
        self.core.send(Field::Installed, Action::Unload);
        self.core.load(
            Field::Remote,
            ActionLoad::CatalogWithFilters(Some(catalog_with_filters::Selected { request })),
        );
    }

    fn next_addons(&mut self) {
        self.core.send(
            Field::Remote,
            Action::CatalogWithFilters(ActionCatalogWithFilters::LoadNextPage),
        );
    }

    fn retry_addon(&mut self) {
        let selected = self.core.read().addon.selected.clone();
        if let Some(selected) = selected {
            // Core caches the last request, including a failure, until it is unloaded.
            self.core.send(Field::Addon, Action::Unload);
            self.open_addon(selected.transport_url);
        }
    }

    fn toggle_addon(
        &mut self,
        install: Option<Descriptor>,
        uninstall: Option<Descriptor>,
        all: bool,
    ) {
        let action = match (install, uninstall, all) {
            (_, Some(addon), false) => ActionCtx::UninstallAddon(addon),
            (_, Some(addon), true) => ActionCtx::UninstallAddonAllProfiles(addon),
            (Some(addon), None, false) => ActionCtx::InstallAddon(addon),
            (Some(addon), None, true) => ActionCtx::InstallAddonAllProfiles(addon),
            (None, None, _) => return,
        };
        self.close_addon_overlay();
        self.core.account(action);
    }

    fn sync_addons(&mut self) {
        self.core.account(ActionCtx::PullAddonsFromAPI);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use stremio_core::types::addon::DescriptorFlags;

    fn addon(url: &str, resources: &str, version: &str, configured: bool) -> Descriptor {
        let manifest: Manifest = serde_json::from_value(serde_json::json!({
            "id": "org.test", "version": version, "name": "Test", "types": ["movie"],
            "resources": resources.split(',').filter(|r| !r.is_empty()).collect::<Vec<_>>(),
            "behaviorHints": {"configurable": configured, "configurationRequired": false},
        }))
        .unwrap();
        Descriptor {
            manifest,
            transport_url: url.parse().unwrap(),
            flags: DescriptorFlags::default(),
        }
    }

    #[test]
    fn links_accept_stremio_and_web_addresses_only() {
        assert_eq!(
            addon_link(" stremio://a.example/x/manifest.json ")
                .unwrap()
                .as_str(),
            "https://a.example/x/manifest.json"
        );
        assert_eq!(
            addon_link("STREMIO://a.example/manifest.json")
                .unwrap()
                .scheme(),
            "https"
        );
        assert_eq!(
            addon_link("http://127.0.0.1:8080/manifest.json")
                .unwrap()
                .port(),
            Some(8080)
        );
        assert_eq!(
            addon_link("https://t.example/d%2Fv/manifest.json//?q=7#x")
                .unwrap()
                .as_str(),
            "https://t.example/d%2Fv/manifest.json?q=7"
        );
        assert_eq!(
            addon_link("stremio://legacy.example/stremio/v1/")
                .unwrap()
                .path(),
            "/stremio/v1"
        );
        for bad in [
            "https://example.invalid/redirect?to=/manifest.json",
            "https://example.invalid/manifest.json.bak",
            "https://example.invalid/",
            "",
            "stremio://",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "not a url",
            "https://",
        ] {
            assert!(addon_link(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn shown_addresses_hide_configuration() {
        let shown = |u: &str| redact(&u.parse().unwrap());
        assert_eq!(
            shown("https://v3-cinemeta.strem.io/manifest.json"),
            "https://v3-cinemeta.strem.io/manifest.json"
        );
        assert_eq!(
            shown("https://t.example/token=SECRET/manifest.json"),
            "https://t.example/…/manifest.json"
        );
        assert_eq!(
            shown("https://user:pw@t.example:8443/manifest.json?key=SECRET"),
            "https://t.example:8443/…/manifest.json"
        );
        assert_eq!(shown("https://t.example/SECRET"), "https://t.example/…");
        assert!(!shown("https://t.example/a/manifest.json#SECRET").contains("SECRET"));
    }

    #[test]
    fn labels_follow_stremio_wording() {
        assert_eq!(
            joined(&["movie".into(), "series".into(), "tv".into()]),
            "movie, series & tv"
        );
        assert_eq!(joined(&["movie".into()]), "movie");
        assert_eq!(type_label("tv"), "TV channel");
        assert_eq!(type_label("anime"), "Anime");
        assert_eq!(catalog_label("community"), "Community Addons");
        assert_eq!(
            configure_link(&"https://a.example/k=1/manifest.json".parse().unwrap()),
            "https://a.example/k=1/configure"
        );
    }

    #[test]
    fn search_matches_name_or_description() {
        let mut a = addon("https://a.example/manifest.json", "stream", "1.0.0", false);
        a.manifest.description = Some("Finds Subtitles".into());
        assert!(matches_query(&a, ""));
        assert!(matches_query(&a, "tes"));
        assert!(matches_query(&a, "subtitles"));
        assert!(!matches_query(&a, "torrents"));
    }

    #[test]
    fn dialog_actions_follow_upstream_rules() {
        let url = "https://a.example/manifest.json";
        let old = addon(url, "stream", "1.0.0", false);
        let new = addon(url, "stream", "1.1.0", true);
        let fresh = permits(None, Some(&new));
        assert!(
            fresh.install
                && !fresh.uninstall
                && !fresh.upgrade
                && fresh.configure
                && !fresh.needs_trust
        );
        let upgrade = permits(Some(&old), Some(&new));
        assert!(upgrade.upgrade && upgrade.uninstall && !upgrade.install);
        assert!(!permits(Some(&old), Some(&old)).upgrade);
        assert!(!permits(Some(&new), Some(&old)).upgrade);
        let mut replacement = new.clone();
        replacement.manifest.id = "other.addon".into();
        assert!(!permits(Some(&old), Some(&replacement)).upgrade);

        let watcher = addon(url, "stream,player", "2.0.0", false);
        assert!(permits(None, Some(&watcher)).needs_trust);
        assert!(permits(Some(&old), Some(&watcher)).needs_trust);
        assert!(!permits(Some(&watcher), Some(&watcher)).needs_trust);

        let mut locked = old.clone();
        locked.flags.protected = true;
        let p = permits(Some(&locked), Some(&new));
        assert!(p.protected && !p.uninstall && !p.upgrade);

        let mut required = new.clone();
        required.manifest.behavior_hints.configuration_required = true;
        let p = permits(None, Some(&required));
        assert!(!p.install && p.configure);
        // The installed copy stays removable when its manifest cannot be fetched.
        assert!(permits(Some(&old), None).uninstall);
    }

    #[test]
    fn guests_manage_addons() {
        assert!(can_manage(&Profile::default()));
    }
}
