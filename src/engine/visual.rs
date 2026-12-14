//! Offline screenshot fixture adapter. Compiled only into the Rust test binary.
use std::{
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};

use rune::{App, AppSpec, Env};
use url::Url;

use super::Engine;
use crate::{
    Page, State,
    ui::{self, settings::Tab},
};

static FIXTURES: OnceLock<PathBuf> = OnceLock::new();

pub(super) fn enabled() -> bool {
    FIXTURES.get().is_some()
}

pub(crate) async fn read(url: &Url) -> Option<Vec<u8>> {
    let root = FIXTURES.get()?;
    let path = root
        .join(url.host_str()?)
        .join(url.path().trim_start_matches('/'));
    let path = tokio::fs::canonicalize(path).await.ok()?;
    if !path.starts_with(root) || tokio::fs::metadata(&path).await.ok()?.len() > 16 * 1024 * 1024 {
        return None;
    }
    tokio::fs::read(path).await.ok()
}

#[test]
#[ignore = "requires offline Web fixtures, use tools/compare-layout.py"]
fn render_reference_pages() {
    let dir = std::env::var_os("RUNE_REFERENCE").expect("set RUNE_REFERENCE");
    let output =
        PathBuf::from(std::env::var_os("RUNE_TEST_SNAPSHOTS").expect("set RUNE_TEST_SNAPSHOTS"));
    std::fs::create_dir_all(&output).unwrap();
    FIXTURES
        .set(Path::new(&dir).join("fixture").canonicalize().unwrap())
        .unwrap();
    let engine = Engine::start(true).unwrap();
    let size = (1440., 900.);
    let spec = AppSpec {
        fonts: &[include_bytes!("../../assets/PlusJakartaSans.ttf")],
        families: ("Plus Jakarta Sans", "ui-monospace"),
        poll: Some(State::poll),
        on_key: Some(State::key),
        ..AppSpec::without_init("Stremio Rune", size, ui::view)
    };
    let mut rt = App::new(spec)
        .init(move || State::new(engine, Arc::new(|| {}), true))
        .headless_runtime(size, Env::new(true, 1.));
    // Match the reference browser's offline setting as well as its fixtures.
    rt.set_network_status(rune::NetworkStatus::OFFLINE);
    // Web captures dismiss this warning before visiting the guest views.
    rt.update(|s, _| {
        s.update_settings(|settings| {
            settings.streaming_server_warning_dismissed =
                Some(chrono::Utc::now() + chrono::Duration::days(1));
        })
    });
    let sizes = std::env::var("RUNE_SIZES").unwrap_or_else(|_| "1440x900".into());
    for size in sizes.split(',') {
        let (w, h) = size.split_once('x').unwrap();
        rt.set_viewport((w.parse().unwrap(), h.parse().unwrap()), 1.);
        for (route, page) in [
            ("board", Page::Board),
            ("discover", Page::Discover),
            ("addons", Page::Addons),
            ("library", Page::Library),
            ("calendar", Page::Calendar),
            ("downloads", Page::Downloads),
            ("search", Page::Search(String::new())),
            ("settings", Page::Settings(None)),
            ("settings-player", Page::Settings(Some(Tab::Player))),
            ("settings-streaming", Page::Settings(Some(Tab::Streaming))),
            (
                "settings-integrations",
                Page::Settings(Some(Tab::Integrations)),
            ),
            ("settings-device", Page::Settings(Some(Tab::Device))),
            ("settings-account", Page::Settings(Some(Tab::Account))),
            ("settings-shortcuts", Page::Settings(Some(Tab::Shortcuts))),
            ("settings-help", Page::Settings(Some(Tab::Help))),
            ("account-menu", Page::Board),
            ("signup", Page::Login),
            ("login", Page::Login),
            ("detail", Page::details("series", "tt0903747", None)),
            (
                "episode",
                Page::details("series", "tt0903747", Some("tt0903747:1:1")),
            ),
        ] {
            if !Path::new(&dir)
                .join(format!("web-{route}-{size}.png"))
                .is_file()
            {
                continue;
            }
            rt.update(|s, _| {
                s.show(page);
                if route == "account-menu" {
                    s.popup("account");
                }
                s.account.registering = route == "signup";
            });
            // Give Core resource updates, image decoding and on-visible handlers
            // time to settle. Fail if one of the reference pages has no data.
            let start = Instant::now();
            let mut idle = 0;
            while idle < 15 || start.elapsed() < Duration::from_millis(300) {
                assert!(
                    start.elapsed() < Duration::from_secs(6),
                    "{route} did not settle"
                );
                rt.update(|s, tx| {
                    if s.poll(0., tx) {
                        idle = 0;
                    } else {
                        idle += 1;
                    }
                    s.toast = None;
                });
                rt.frame(1. / 60.);
                std::thread::sleep(Duration::from_millis(9));
            }
            let tree = rt.accessibility_json().to_string();
            if matches!(route, "detail" | "episode") {
                rt.update(|s, _| {
                    assert!(
                        s.core.read().details.meta_items.iter().any(|m| m
                            .content
                            .as_ref()
                            .and_then(|c| c.ready())
                            .is_some_and(|m| m.preview.name == "Breaking Bad")),
                        "Missing reference metadata"
                    )
                });
            }
            let (w, h, rgba) = rt.capture_subtree_pixels("app").unwrap().to_rgba().unwrap();
            image::save_buffer(
                output.join(format!("rune-{route}-{size}.png")),
                &rgba,
                w,
                h,
                image::ColorType::Rgba8,
            )
            .unwrap();
            std::fs::write(output.join(format!("rune-{route}-{size}.json")), tree).unwrap();
        }
    }
}
