//! Model and native sign-in flow with deterministic responses at the HTTP boundary.
//! No test that uses this Core environment can contact the account API.
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use rune::{Env, Runtime, SecretInput};
use serde_json::{Value, json};
use stremio_core::{
    constants::PROFILE_STORAGE_KEY, runtime::msg::ActionCtx, types::profile::Profile,
};

use super::{Engine, platform, storage};
use crate::{Page, State, ui};

mod collection;
mod history;

const NOW: &str = "2026-01-01T00:00:00.000Z";
static DELAY_COLLECTION: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static RELEASE_COLLECTION: tokio::sync::Notify = tokio::sync::Notify::const_new();
static ADDONS_OFFLINE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static PROVIDER_IMPORT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static PREVIEW_FAILED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static TEST_SERVICE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(super) fn allow_service(url: &url::Url) -> bool {
    TEST_SERVICE.load(std::sync::atomic::Ordering::Relaxed)
        && url.origin() == stremio_core::constants::STREAMING_SERVER_URL.origin()
}

pub(super) static REQUESTS: Mutex<Vec<(String, Value)>> = Mutex::new(Vec::new());

fn user(id: &str) -> Value {
    let mut user = json!({"_id":id,"email":"demo@example.invalid",
        "lastModified":NOW,"dateRegistered":NOW,"premium_expire":"2099-12-30T23:59:59.000Z","gdpr_consent":{"privacy":true,"marketing":false,"tos":true},
        "premiumPrefs":{"userProfiles":{
            "fixture-user":{"name":"Primary","hasPin":true,"canManageAddons":true},
            "second":{"name":"Secondary","hasPin":false,"canManageAddons":collection::second_editable()},
            "third":{"name":"Over limit","hasPin":false,"locked":true,"canManageAddons":false}
        }},
        "features":{"profiles":2,"downloads":true,"catalogWeights":true,"streamPresets":true}
    });
    if id == "second" {
        user["parent_id"] = json!("fixture-user");
    }
    user
}

pub(super) async fn reply(request: reqwest::Request) -> reqwest::Response {
    let url = request.url();
    if url.host_str() == Some("www.strem.io") && url.path().starts_with("/login-") {
        let (path, state) = url.path().rsplit_once('/').unwrap();
        assert_eq!(state.len(), 32);
        assert!(state.bytes().all(|b| b.is_ascii_hexdigit()));
        let email = if PROVIDER_IMPORT.load(std::sync::atomic::Ordering::SeqCst) {
            "source@example.invalid"
        } else {
            "demo@example.invalid"
        };
        return response(match path {
            "/login-fb-get-acc" => json!({"user":{"email":email, "fbLoginToken":"fixture-fb"}}),
            "/login-apple-get-acc" => {
                json!({"user":{"email":email, "token":"fixture-apple", "sub":"fixture-id"}})
            }
            _ => panic!("Invalid browser login endpoint"),
        });
    }
    let body = request
        .body()
        .and_then(reqwest::Body::as_bytes)
        .and_then(|s| serde_json::from_slice::<Value>(s).ok())
        .unwrap_or(Value::Null);
    REQUESTS
        .lock()
        .unwrap()
        .push((url.as_str().to_owned(), body.clone()));
    if let Some(result) = collection::intercept(url).await {
        return response(result);
    }
    if url.path() == "/api/addonCollectionGet"
        && DELAY_COLLECTION.load(std::sync::atomic::Ordering::SeqCst)
    {
        RELEASE_COLLECTION.notified().await;
    }
    let result = match (url.host_str(), url.path()) {
        (Some("api.strem.io"), "/api/login")
            if body["facebook"] == true && body["password"] == "fixture-fb" =>
        {
            if body["email"] == "source@example.invalid" {
                json!({"authKey":"source-session","user":user("source")})
            } else {
                json!({"authKey":"demo-session","user":user("fixture-user")})
            }
        }
        (Some("api.strem.io"), "/api/authWithApple") => {
            assert_eq!(body["token"], "fixture-apple");
            assert_eq!(body["sub"], "fixture-id");
            assert_eq!(body["name"], "");
            if body["email"] == "source@example.invalid" {
                json!({"authKey":"source-session","user":user("source")})
            } else {
                json!({"authKey":"demo-session","user":user("fixture-user")})
            }
        }
        (Some("api.strem.io"), "/api/login") if body["password"] != "local-test" => {
            return response(json!({"error":{"code":1,"message":"Bad login"}}));
        }
        (Some("api.strem.io"), "/api/login") if body["email"] == "source@example.invalid" => {
            json!({
                "authKey":"source-session","user":user("source")
            })
        }
        (Some("api.strem.io"), "/api/premiumPrefs/importAccount") => json!({
            "profileId":body["profileId"],
            "imported":{"libraryItems":4,"addons":2},
            "skipped":{"libraryItems":1,"addons":0}
        }),
        (Some("api.strem.io"), "/api/premiumPrefs/getProfilesAddons") => json!({
            "profiles":{"second":{"addons":[{
                "transportUrl":"https://profiles.invalid/installed/manifest.json",
                "flags":{"protected":true},
                "manifest":{"id":"profile.protected","version":"1.0.0","name":"Protected addon",
                "types":["movie"],"resources":["catalog"],
                "catalogs":[{"type":"movie","id":"choices","name":"Profile favorites"}]}
            }]}}
        }),
        (Some("profiles.invalid"), "/new/manifest.json") => {
            if !PREVIEW_FAILED.swap(true, std::sync::atomic::Ordering::SeqCst) {
                return response(json!({"error":"temporary"}));
            }
            return response(json!({
                "id":"profile.shared", "version":"2.0.0", "name":"Profile addon",
                "types":["movie"], "resources":["player","stream"], "catalogs":[]
            }));
        }
        (Some("api.strem.io"), "/api/login" | "/api/loginWithToken" | "/api/register") => json!({
            "authKey":"demo-session","user":user("fixture-user")
        }),
        (Some("api.strem.io"), "/api/premiumPrefs/authenticateProfile") => {
            let id = body["profileId"].as_str().unwrap_or_default();
            if id == "fixture-user" && body["pin"] != "9672" {
                return response(json!({"error":{"code":1,"message":"Incorrect PIN"}}));
            }
            json!({"authKey":format!("session-{id}"),"user":user(id)})
        }
        (Some("api.strem.io"), "/api/getUser") => user(if body["authKey"] == "session-second" {
            "second"
        } else {
            "fixture-user"
        }),
        (Some("api.strem.io"), "/api/addonCollectionGet" | "/api/addonCollectionSet")
            if ADDONS_OFFLINE.load(std::sync::atomic::Ordering::Relaxed) =>
        {
            return response(
                json!({"error":{"code":1000,"message":"Add-on collection unavailable"}}),
            );
        }
        (
            Some("api.strem.io"),
            "/api/premiumPrefs/setProfileAddons"
            | "/api/premiumPrefs/saveProfileCatalogWeights"
            | "/api/datastorePut"
            | "/api/addonCollectionSet"
            | "/api/premiumPrefs/saveStreamPresets",
        ) => {
            json!({"success":true})
        }
        (Some("api.strem.io"), "/api/addonCollectionGet") => json!({
            "lastModified":NOW, "addons":[{"transportUrl":"https://addon.invalid/configured/manifest.json","manifest":{
                "id":"example.fixture","types":["movie"],"idPrefixes":["sample:"],"resources":["catalog","stream","meta"],
                "version":"1.0.0","name":"Account addon","catalogs":[{"type":"movie","id":"picks","name":"Account picks"}]
            }}]
        }),
        (Some("api.strem.io"), "/api/datastoreGet" | "/api/datastoreMeta") => {
            collection::library_reply(url.path(), &body)
        }
        (Some("api.strem.io"), "/api/logout") => json!({"success":true}),
        (Some("link.stremio.com"), "/api/v2/create") => {
            json!({"code":"TEST","link":"https://link.stremio.com/TEST","qrcode":"unused"})
        }
        (Some("link.stremio.com"), "/api/v2/read") => json!({"authKey":"demo-link-code"}),
        (Some("addon.invalid"), "/configured/meta/series/sample%3Aseries.json") => {
            return response(json!({"meta":{
                "type":"series","id":"sample:series","name":"Transition test",
                "videos":[
                    {"id":"sample:series:1:1","title":"First", "season":1,"episode":1,"released":NOW},
                    {"id":"sample:series:1:2","title":"Second","season":1,"episode":2,"released":NOW}
                ]
            }}));
        }
        (Some("addon.invalid"), "/configured/catalog/movie/picks.json") => {
            return response(json!({
                "metas":[{"id":"sample:one","name":"Account catalog title","type":"movie"}]
            }));
        }
        _ => return response(json!({"error":{"code":404,"message":"Unused fixture endpoint"}})),
    };
    response(json!({"result":result}))
}

fn response(value: Value) -> reqwest::Response {
    http::Response::builder()
        .header(http::header::CONTENT_TYPE, "application/json")
        .body(value.to_string())
        .unwrap()
        .into()
}

#[track_caller]
fn wait(rt: &mut Runtime<State>, target: impl Fn(&State) -> bool) {
    let start = Instant::now();
    loop {
        let mut done = false;
        rt.update(|s, tx| {
            s.poll(0., tx);
            done = target(s);
        });
        if done {
            return;
        }
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "Timed out waiting for the account. Requests: {:?}",
            REQUESTS
                .lock()
                .unwrap()
                .iter()
                .map(|(url, _)| url)
                .collect::<Vec<_>>()
        );
        std::thread::park_timeout(Duration::from_millis(10));
    }
}

// Optional local captures of the synthetic account, never an actual user's data.
fn capture(rt: &mut Runtime<State>, file: &str) {
    let Some(dir) = std::env::var_os("RUNE_TEST_SNAPSHOTS") else {
        return;
    };
    for _ in 0..36 {
        rt.frame(1.0 / 60.0);
    }
    let (w, h, bytes) = rt.capture_subtree_pixels("app").unwrap().to_rgba().unwrap();
    image::save_buffer(
        std::path::PathBuf::from(dir).join(file),
        &bytes,
        w,
        h,
        image::ColorType::Rgba8,
    )
    .unwrap();
}

fn check_stream_presets(rt: &mut Runtime<State>) {
    rt.set_viewport((1280., 1500.), 1.);
    rt.click("settings-content");
    assert!(
        rt.accessibility_json()
            .to_string()
            .contains("configure-cinemeta")
    );
    rt.click("new-preset");
    rt.click("preset-name");
    rt.paste("Cinema");
    rt.click("preset-include-tag-1");
    rt.click("preset-exclude-tag-0");
    rt.click("preset-include");
    rt.paste("720p, 1080p");
    capture(rt, "supporter-content.png");
    rt.click("create-preset");
    wait(rt, |s| {
        s.core
            .read()
            .ctx
            .stream_presets
            .presets
            .contains_key("cinema")
    });
    rt.click("select-preset-0");
    wait(rt, |s| s.core.read().ctx.stream_presets.has_active_preset());
    rt.update(|s, _| {
        let model = s.core.read();
        let (_, preset) = model.ctx.stream_presets.get_active_preset().unwrap();
        assert_eq!(preset.include, ["1080p", "720p"]);
        assert_eq!(preset.exclude, ["cam"]);
    });
    wait(rt, |_| {
        REQUESTS.lock().unwrap().iter().any(|(url, body)| {
            url.ends_with("/api/premiumPrefs/saveStreamPresets")
                && body["streamPresets"]["cinema"]["name"] == "Cinema"
        })
    });
    rt.click("select-preset-0");
    wait(rt, |s| {
        !s.core.read().ctx.stream_presets.has_active_preset()
    });
    rt.set_viewport((1280., 800.), 1.);
}

fn check_profile_tools(rt: &mut Runtime<State>) {
    rt.set_viewport((1360., 1080.), 1.);
    rt.click("settings-profiles");
    wait(rt, |s| {
        s.core
            .read()
            .profiles
            .profiles
            .get(1)
            .is_some_and(|p| p.addons.is_some())
    });
    rt.frame(0.);
    rt.click("customize-1");
    rt.frame(0.);
    let tree = rt.accessibility_json().to_string();
    assert!(tree.contains("Profile favorites"));
    assert!(!tree.contains("profile-uninstall-0"));
    rt.click("visibility-0");
    wait(rt, |_| {
        REQUESTS.lock().unwrap().iter().any(|(url, b)| {
            url.ends_with("/saveProfileCatalogWeights") && b["profileId"] == "second"
        })
    });
    rt.update(|s, _| {
        let m = s.core.read();
        assert!(
            m.profiles.profiles[1]
                .content_settings
                .as_ref()
                .unwrap()
                .items
                .values()
                .any(|v| v.hidden)
        );
        assert!(!m.ctx.content_settings.items.values().any(|v| v.hidden));
    });
    rt.click("profile-url");
    rt.paste("https://profiles.invalid/new/manifest.json");
    rt.click("profile-preview");
    wait(rt, |s| {
        s.core
            .read()
            .addon
            .remote_addon
            .as_ref()
            .is_some_and(|a| a.content.is_err())
    });
    rt.frame(0.);
    rt.click("profile-preview-retry");
    wait(rt, |s| {
        s.core
            .read()
            .addon
            .remote_addon
            .as_ref()
            .is_some_and(|a| a.content.is_ready())
    });
    rt.frame(0.);
    assert!(
        rt.accessibility_json()
            .to_string()
            .contains("profile-addon-trust")
    );
    capture(rt, "profile-addons.png");
    rt.click("profile-addon-trust");
    rt.click("profile-install");
    wait(rt, |_| {
        REQUESTS.lock().unwrap().iter().any(|(url, b)| {
            url.ends_with("/setProfileAddons")
                && b["profileId"] == "second"
                && b["addAddon"]["manifest"]["id"] == "profile.shared"
        })
    });
    rt.update(|s, _| {
        let m = s.core.read();
        assert_eq!(m.profiles.profiles[1].addons.as_ref().unwrap().len(), 2);
        assert_eq!(m.ctx.profile.addons.len(), 1);
    });
    rt.frame(0.);
    rt.click("profile-uninstall-1");
    rt.click("option-1");
    wait(rt, |_| {
        REQUESTS.lock().unwrap().iter().any(|(url, b)| {
            url.ends_with("/setProfileAddons")
                && b["profileId"] == "second"
                && b["removeAddon"] == "https://profiles.invalid/new/manifest.json"
        })
    });
    collection::rejected_secondary_edit(rt);
    rt.click("profile-done");
    rt.click("begin-import");
    rt.click("import-target");
    rt.frame(0.);
    assert!(!rt.accessibility_json().to_string().contains("Over limit"));
    rt.click("option-1");
    rt.click("import-email");
    rt.paste("source@example.invalid");
    rt.click("import-password");
    rt.paste("wrong");
    rt.click("import-consent");
    rt.click("confirm-import");
    wait(rt, |s| !s.settings.import_busy());
    rt.frame(0.);
    assert!(rt.accessibility_json().to_string().contains("Bad login"));
    assert!(
        !REQUESTS
            .lock()
            .unwrap()
            .iter()
            .any(|(url, _)| url.ends_with("/importAccount"))
    );
    rt.click("import-password");
    rt.paste("local-test");
    rt.click("import-consent");
    capture(rt, "import-confirmation.png");
    assert!(!rt.accessibility_json().to_string().contains("local-test"));
    rt.click("confirm-import");
    wait(rt, |s| {
        !s.settings.import_busy()
            && s.toast
                .as_ref()
                .is_some_and(|(m, _)| m.contains("Imported 4 library items"))
    });
    rt.update(|s, _| {
        assert_eq!(s.core.read().ctx.profile.uid().unwrap().0, "fixture-user");
        let calls = REQUESTS.lock().unwrap();
        assert!(calls.iter().any(|(url, b)| url.ends_with("/importAccount")
            && b["profileId"] == "second"
            && b["authKey"] == "demo-session"
            && b["sourceAuthKey"] == "source-session"
            && b.get("password").is_none()));
        assert!(
            calls
                .iter()
                .any(|(url, b)| url.ends_with("/logout") && b["authKey"] == "source-session")
        );
    });
    PROVIDER_IMPORT.store(true, std::sync::atomic::Ordering::SeqCst);
    for method in ["facebook-login", "apple-login"] {
        wait(rt, |s| {
            s.core
                .read()
                .profiles
                .profiles
                .iter()
                .any(|p| p.id.0 == "second")
        });
        rt.frame(0.);
        rt.click("begin-import");
        rt.click("import-target");
        rt.click("option-1");
        rt.click("import-consent");
        rt.frame(0.);
        let before = REQUESTS.lock().unwrap().len();
        rt.click(method);
        wait(rt, |s| {
            !s.settings.import_busy()
                && REQUESTS.lock().unwrap()[before..].iter().any(|(url, b)| {
                    url.ends_with("/importAccount")
                        && b["profileId"] == "second"
                        && b["sourceAuthKey"] == "source-session"
                })
        });
        rt.update(|s, _| assert_eq!(s.core.read().ctx.profile.uid().unwrap().0, "fixture-user"));
    }
    PROVIDER_IMPORT.store(false, std::sync::atomic::Ordering::SeqCst);
    rt.set_viewport((1280., 800.), 1.);
}

fn check_supporter_navigation(rt: &mut Runtime<State>) {
    rt.frame(0.);
    assert!(
        rt.accessibility_json()
            .to_string()
            .contains("supporters-welcome")
    );
    capture(rt, "supporter-welcome.png");
    rt.click("welcome-next");
    rt.frame(0.);
    rt.click("nav-minimalistic");
    wait(rt, |s| ui::floating(&s.core.read().ctx.profile));
    rt.frame(0.);
    rt.click("welcome-back");
    rt.frame(0.);
    rt.click("welcome-next");
    rt.frame(0.);
    rt.click("nav-standard");
    wait(rt, |s| !ui::floating(&s.core.read().ctx.profile));
    for step in 1..9 {
        rt.frame(0.);
        rt.update(|s, _| assert_eq!(s.board.welcome_step, step));
        capture(rt, &format!("supporter-step-{step}.png"));
        rt.click("welcome-next");
    }
    wait(rt, |s| {
        s.core
            .read()
            .ctx
            .profile
            .settings
            .supporters_welcome_dismissed
            .is_some()
    });
    rt.frame(0.);
    assert!(
        !rt.accessibility_json()
            .to_string()
            .contains("supporters-welcome")
    );
    rt.update(|s, _| s.go(Page::Settings(None)));
    rt.frame(0.);
    assert!(
        rt.accessibility_json()
            .to_string()
            .contains("nav-minimalistic")
    );
    rt.click("nav-minimalistic");
    wait(rt, |s| ui::floating(&s.core.read().ctx.profile));
    rt.frame(0.);
    capture(rt, "supporter-settings.png");
    let tree = rt.accessibility_json().to_string();
    assert!(tree.contains("nav-search") && !tree.contains("nav-settings"));
    rt.click("nav-search");
    rt.frame(0.);
    assert!(rt.accessibility_json().to_string().contains("search-back"));
    rt.click("search-back");
    rt.frame(0.);
    capture(rt, "supporter-board.png");
    rt.click("nav-library");
    rt.update(|s, _| assert_eq!(s.page, Page::Library));
    rt.frame(0.);
    rt.click("account");
    rt.frame(0.);
    rt.click("menu-settings");
    rt.frame(0.);
    rt.click("nav-standard");
    wait(rt, |s| !ui::floating(&s.core.read().ctx.profile));
    rt.frame(0.);
    assert!(rt.accessibility_json().to_string().contains("nav-settings"));
}

fn failed_addon_save(rt: &mut Runtime<State>) {
    for (choice, reload) in [("option-1", false), ("option-2", true)] {
        ADDONS_OFFLINE.store(true, std::sync::atomic::Ordering::Relaxed);
        rt.update(|s, _| s.core.account(ActionCtx::PushAddonsToAPI));
        wait(rt, |s| s.core.can_resolve_addons());
        ADDONS_OFFLINE.store(false, std::sync::atomic::Ordering::Relaxed);
        let before = REQUESTS.lock().unwrap().len();
        rt.update(|s, _| s.refresh());
        wait(rt, |_| {
            REQUESTS.lock().unwrap()[before..]
                .iter()
                .any(|(url, _)| url.ends_with("/getUser"))
        });
        assert!(
            !REQUESTS.lock().unwrap()[before..]
                .iter()
                .any(|(url, _)| url.ends_with("/addonCollectionGet"))
        );
        rt.frame(0.);
        assert!(
            rt.accessibility_json()
                .to_string()
                .contains("addons-unsaved")
        );
        rt.click("resolve-addons");
        rt.frame(0.);
        rt.click(choice);
        wait(rt, |s| !s.core.addons_unsaved());
        let endpoint = if reload {
            "/addonCollectionGet"
        } else {
            "/addonCollectionSet"
        };
        assert!(
            REQUESTS.lock().unwrap()[before..]
                .iter()
                .any(|(url, _)| url.ends_with(endpoint))
        );
        rt.update(|s, _| assert_eq!(s.core.read().ctx.profile.addons.len(), usize::from(reload)));
    }
}

#[test]
fn email_and_link_login_restore_configured_addons_library_and_session() {
    let state = State::new(Engine::start(true).unwrap(), Arc::new(|| {}), true);
    let mut rt = Runtime::new(state, ui::view, (1280., 800.), Env::new(true, 1.));
    rt.update(|s, _| {
        s.go(Page::Login);
        s.account.email.replace_text("demo@example.invalid");
        s.account.password = SecretInput::new("wrong".to_string());
        s.login();
        assert!(s.account.password.is_empty());
    });
    wait(&mut rt, |s| {
        !s.account.waiting && s.account.error.as_deref() == Some("Bad login")
    });
    rt.update(|s, _| {
        assert!(s.core.read().ctx.profile.auth.is_none());
        s.account.password = SecretInput::new("local-test".to_string());
        s.login();
    });
    wait(&mut rt, |s| {
        s.page == Page::Board && s.core.read().ctx.profile.auth.is_some()
    });
    rt.update(|s, _| {
        let m = s.core.read();
        assert_eq!(m.ctx.profile.addons.len(), 1);
        assert_eq!(m.ctx.profile.addons[0].manifest.id, "example.fixture");
        assert_eq!(m.ctx.library.items["sample:one"].state.time_offset, 16000);
        assert_eq!(m.resume.items.len(), 1);
    });
    wait(&mut rt, |s| {
        s.core.read().board.catalogs.iter().flatten().any(|p| {
            p.content
                .as_ref()
                .and_then(|l| l.ready())
                .is_some_and(|items| items.iter().any(|i| i.name == "Account catalog title"))
        })
    });
    check_supporter_navigation(&mut rt);
    check_stream_presets(&mut rt);
    check_profile_tools(&mut rt);
    history::early_skip(&mut rt);
    platform::drain();
    let stored = storage::store().read(PROFILE_STORAGE_KEY).unwrap().unwrap();
    let profile: Profile = serde_json::from_slice(&stored).unwrap();
    assert!(profile.auth.is_some());
    assert_eq!(
        profile.addons[0].transport_url.path(),
        "/configured/manifest.json"
    );
    rt.update(|s, _| {
        let page = s.page.clone();
        s.logout();
        // Core has already cleared the model, but the UI has not consumed
        // UserLoggedOut yet. Neither a second login nor its link may start.
        assert!(s.core.read().ctx.profile.auth.is_none());
        s.go(Page::Login);
        s.link_login(false);
        assert!(s.account.link.is_none() && s.page == page);
    });
    for method in ["browser-login", "facebook-login", "apple-login", "qr-login"] {
        wait(&mut rt, |s| {
            !s.account.waiting && s.core.read().ctx.profile.auth.is_none() && s.page == Page::Board
        });
        rt.update(|s, _| {
            assert!(s.core.read().ctx.library.items.is_empty());
            if matches!(method, "qr-login" | "browser-login") {
                s.popup("desktop-actions");
            } else {
                s.go(Page::Login);
            }
        });
        rt.frame(0.);
        if method == "facebook-login" {
            rt.click(method);
            rt.frame(0.);
            rt.click("cancel-provider");
            rt.update(|s, _| assert!(s.account.provider.is_none() && !s.account.waiting));
        }
        rt.click(method);
        wait(&mut rt, |s| {
            s.page == Page::Board && s.core.read().ctx.profile.auth.is_some()
        });
        if method != "qr-login" {
            rt.update(|s, _| s.logout());
        }
    }
    {
        let requests = REQUESTS.lock().unwrap();
        let body = |endpoint: &str| {
            requests
                .iter()
                .find(|(url, _)| url.ends_with(endpoint))
                .map(|i| i.1.clone())
                .unwrap()
        };
        assert_eq!(body("loginWithToken")["token"], "demo-link-code");
        assert_eq!(body("addonCollectionGet")["authKey"], "demo-session");
        assert_eq!(body("datastoreGet")["all"], true);
        assert!(
            !requests
                .iter()
                .any(|(url, _)| url.ends_with("addonCollectionSet"))
        );
    }
    ADDONS_OFFLINE.store(true, std::sync::atomic::Ordering::Relaxed);
    let before = REQUESTS.lock().unwrap().len();
    rt.update(|s, _| {
        s.go(Page::Addons);
        s.window_focus(false);
        s.window_focus(true);
        s.window_focus(true);
    });
    wait(&mut rt, |_| {
        let requests = REQUESTS.lock().unwrap();
        ["getUser", "addonCollectionGet", "datastoreMeta"]
            .iter()
            .all(|endpoint| {
                requests[before..]
                    .iter()
                    .any(|(url, _)| url.ends_with(endpoint))
            })
    });
    wait(&mut rt, |s| s.core.read().ctx.profile.addons_locked);
    rt.frame(0.);
    assert!(rt.accessibility_json().to_string().contains("addons-sync"));
    rt.update(|s, _| {
        let addon = s.core.read().ctx.profile.addons[0].clone();
        assert_eq!(addon.manifest.id, "example.fixture");
        s.core.account(ActionCtx::UninstallAddon(addon));
        assert_eq!(s.core.read().ctx.profile.addons.len(), 1);
    });
    ADDONS_OFFLINE.store(false, std::sync::atomic::Ordering::Relaxed);
    rt.click("addons-sync");
    wait(&mut rt, |s| !s.core.read().ctx.profile.addons_locked);
    assert!(
        !REQUESTS
            .lock()
            .unwrap()
            .iter()
            .any(|(url, _)| url.ends_with("/addonCollectionSet"))
    );
    // Delay a successful focus refresh until after the user requests an
    // uninstall. An unguarded pull would restore the removed add-on.
    let before_pull = REQUESTS.lock().unwrap().len();
    DELAY_COLLECTION.store(true, std::sync::atomic::Ordering::SeqCst);
    rt.update(|s, _| {
        s.focus_sync = Default::default();
        s.window_focus(false);
        s.window_focus(true);
    });
    wait(&mut rt, |_| {
        REQUESTS.lock().unwrap()[before_pull..]
            .iter()
            .any(|(url, _)| url.ends_with("/addonCollectionGet"))
    });
    rt.update(|s, _| {
        let addon = s.core.read().ctx.profile.addons[0].clone();
        s.core.account(ActionCtx::UninstallAddon(addon));
        assert_eq!(
            s.core.read().ctx.profile.addons.len(),
            1,
            "edit must wait for refresh"
        );
        s.core.sync();
        DELAY_COLLECTION.store(false, std::sync::atomic::Ordering::SeqCst);
        RELEASE_COLLECTION.notify_one();
        s.core.account(ActionCtx::LibraryItemMarkAsWatched {
            id: "sample:one".into(),
            is_watched: true,
        });
    });
    wait(&mut rt, |s| {
        let sent = REQUESTS.lock().unwrap();
        sent.iter()
            .any(|(url, b)| url.ends_with("/addonCollectionSet") && b["authKey"] == "demo-session")
            && sent
                .iter()
                .any(|(url, b)| url.ends_with("/datastorePut") && b["authKey"] == "demo-session")
            && s.core.read().ctx.profile.addons.is_empty()
    });
    assert_eq!(
        REQUESTS.lock().unwrap()[before_pull..]
            .iter()
            .filter(|(url, _)| url.ends_with("/addonCollectionGet"))
            .count(),
        1
    );
    // REQUESTS records the write before the driver receives the reply.
    // A second full-list save is deliberately ignored while the first is
    // pending. Finish the successful uninstall before simulating an outage.
    wait(&mut rt, |s| !s.core.inner.addons().busy());
    rt.update(|s, _| {
        assert!(!s.core.addons_unsaved() && !s.core.has_pending_addon_edits());
    });
    failed_addon_save(&mut rt);
    rt.update(|s, tx| {
        s.session = crate::account::Session::restore(&s.core.read().ctx.profile);
        assert!(s.session.locked);
        s.show(Page::Profiles);
        s.open_link("stremio:///calendar");
        s.back();
        assert_eq!(s.page, Page::Profiles);
        assert_eq!(s.core.read().profiles.profiles.len(), 3);
        s.select_profile("third".to_owned().try_into().unwrap(), tx);
        assert!(s.account.switch_to.is_none() && !s.account.waiting && s.session.locked);
        s.select_profile("fixture-user".to_owned().try_into().unwrap(), tx);
        s.account.password = SecretInput::new("1234".to_string());
        s.switch_profile();
        assert!(s.account.password.is_empty());
    });
    wait(&mut rt, |s| {
        !s.account.waiting && s.account.error.as_deref() == Some("Incorrect PIN")
    });
    rt.update(|s, _| {
        assert!(s.session.locked);
        s.account.password = SecretInput::new("9672".to_string());
        s.switch_profile();
    });
    wait(&mut rt, |s| !s.session.locked && s.page == Page::Calendar);
    rt.update(|s, tx| {
        s.go(Page::Profiles);
        s.select_profile("second".to_owned().try_into().unwrap(), tx);
    });
    wait(&mut rt, |s| {
        s.page == Page::Board
            && s.core
                .read()
                .ctx
                .profile
                .auth
                .as_ref()
                .is_some_and(|a| a.user.is_profile_user())
    });
    rt.update(|s, _| {
        let m = s.core.read();
        assert_eq!(
            crate::account::current(&m.ctx.profile)
                .unwrap()
                .can_manage_addons,
            Some(false)
        );
        assert!(!crate::ui::addons::can_manage(&m.ctx.profile));
        drop(m);
        s.settings_route(Some("content"));
    });
    rt.frame(0.);
    let restricted = rt.accessibility_json().to_string();
    assert!(!restricted.contains("configure-cinemeta"));
    assert!(!restricted.contains("Organize content"));
    assert!(restricted.contains("new-preset"));
    rt.update(|s, _| {
        s.logout();
    });
    wait(&mut rt, |s| {
        !s.account.waiting && s.core.read().ctx.profile.auth.is_none() && s.page == Page::Board
    });
    rt.update(|s, _| {
        s.go(Page::Login);
        s.account.registering = true;
        s.account.email.replace_text("demo@example.invalid");
        s.account.password = SecretInput::new("registration-test".to_string());
        s.account.confirm = SecretInput::new("registration-test".to_string());
        s.login();
        assert!(!s.account.waiting);
        s.account.terms = true;
        s.account.privacy = true;
        s.login();
        assert!(s.account.waiting);
        assert!(s.account.password.is_empty() && s.account.confirm.is_empty());
    });
    wait(&mut rt, |s| {
        s.page == Page::Board && s.core.read().ctx.profile.auth.is_some()
    });
    let requests = REQUESTS.lock().unwrap();
    let register = requests
        .iter()
        .find(|(url, _)| url.ends_with("/register"))
        .unwrap();
    assert_eq!(register.1["gdpr_consent"]["marketing"], false);
    assert_eq!(register.1["gdpr_consent"]["privacy"], true);
    drop(requests);
    collection::exercise(&mut rt);
}

#[test]
#[ignore = "requires tools/prepare-service, node, and a free port 11470"]
fn download_through_the_packaged_stremio_service() {
    use super::{Field, IO, server};
    use hyper_util::rt::TokioIo;
    use std::{fs, net::TcpListener, sync::atomic::Ordering};
    use stremio_core::{
        models::common::Loadable,
        runtime::msg::{Action, ActionStreamingServer},
        types::resource::StreamSource,
    };
    use tower_service::Service;

    drop(TcpListener::bind("127.0.0.1:11470").expect("port 11470 must be unused"));
    let state = State::new(Engine::start(true).unwrap(), Arc::new(|| {}), true);
    let file = std::env::current_exe()
        .unwrap()
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("stremio-service/server.js");
    fs::create_dir_all(server::cache().parent().unwrap()).unwrap();
    fs::copy(file, server::cache()).expect("use tools/prepare-service target/debug first");
    let mut rt = Runtime::new(state, ui::view, (1280., 800.), Env::new(true, 1.));
    rt.update(|s, _| {
        s.go(Page::Login);
        s.account.email.replace_text("demo@example.invalid");
        s.account.password = SecretInput::new("local-test".to_string());
        s.login();
    });
    wait(&mut rt, |s| {
        s.page == Page::Board && s.core.read().ctx.profile.auth.is_some()
    });
    let path = super::directory().join("source.mp4");
    let status = std::process::Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x180:rate=12",
            "-t",
            "4",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-movflags",
            "+faststart",
        ])
        .arg(&path)
        .status()
        .unwrap();
    assert!(status.success());
    let fixture = fs::read(&path).unwrap();
    let listener = IO
        .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
        .unwrap();
    let source = url::Url::parse(&format!(
        "http://{}/source.mp4?a=one&b=two",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    let serve = IO.spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            let file = path.clone();
            tokio::spawn(async move {
                let handler = hyper::service::service_fn(move |req| {
                    let mut file = tower_http::services::ServeFile::new(file.clone());
                    async move { file.call(req).await }
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(socket), handler)
                    .await;
            });
        }
    });
    TEST_SERVICE.store(true, Ordering::Relaxed);
    let (source, fixture, queued_video) = if let Ok(seed) = std::env::var("RUNE_TEST_LOCAL_SEED") {
        // tests/torrent.py supplies the generated clip and loopback peer.
        let (hash, port, clip): (String, u16, String) = serde_json::from_str(&seed).unwrap();
        let stream = serde_json::from_value(json!({
            "infoHash": hash, "fileIdx": 0,
            "sources": [format!("tracker:http://127.0.0.1:{port}/announce")]
        }))
        .unwrap();
        let url =
            crate::playback::media_url(&stream, &stremio_core::constants::STREAMING_SERVER_URL)
                .unwrap();
        rt.update(|s, _| {
            // Simulate a completed profile switch before the first frame
            // polls the companion. The old profile's queue must be empty.
            s.request_service(ui::service::ServiceRequest::Download(
                url.clone(),
                "Previous profile".into(),
                Default::default(),
            ));
            assert_eq!(s.service.pending_count(), 1);
            s.account_changed();
            assert_eq!(s.service.pending_count(), 0);
        });
        wait(&mut rt, |s| s.core.read().server.settings.is_err());
        (url, fs::read(clip).unwrap(), Some(stream))
    } else {
        rt.update(|s, _| {
            let folder = server::profile_dir(&s.core.read().ctx.profile);
            fs::create_dir_all(&folder).unwrap();
            fs::write(folder.join("start-service"), b"1").unwrap();
            s.reset_service();
        });
        wait(&mut rt, |s| {
            let m = s.core.read();
            m.server.ipc_key.is_some() && m.server.settings.is_ready()
        });
        (source, fixture, None)
    };
    rt.update(|s, _| {
        s.download_media(source.clone(), "Fixture".into(), Default::default());
        if let Some(stream) = queued_video {
            s.play(
                crate::playback::selection(stream, None, None),
                "Cancelled playback".into(),
            );
            s.download_media(source.clone(), "Fixture".into(), Default::default());
            assert_eq!(
                s.service.pending_count(),
                2,
                "one download and one playback"
            );
            s.go(Page::Downloads);
            assert_eq!(s.service.pending_count(), 1, "only the download survives");
        } else {
            s.go(Page::Downloads);
        }
    });
    wait(&mut rt, |s| {
        let m = s.core.read();
        if let Some(job) = m
            .server
            .downloads
            .as_ref()
            .and_then(Loadable::ready)
            .and_then(|jobs| jobs.iter().find(|d| d.status == "error"))
        {
            panic!("Local download failed: {:?}", job.error);
        }
        if let Some(Loadable::Err(err)) = &m.server.downloads {
            panic!("Downloader rejected response: {}", err.message());
        }
        m.server
            .downloads
            .as_ref()
            .and_then(Loadable::ready)
            .is_some_and(|d| d.iter().any(|job| job.status == "finished"))
    });
    let mut remove = None;
    rt.update(|s, _| {
        let m = s.core.read();
        let server = &m.server;
        assert!(
            s.playing.is_none(),
            "navigation must cancel pending playback"
        );
        let jobs = server.downloads.as_ref().and_then(Loadable::ready).unwrap();
        assert_eq!(jobs.len(), 1);
        let job = &jobs[0];
        assert_eq!(job.url, source.as_str());
        assert_eq!(job.downloaded as usize, fixture.len());
        assert_eq!(job.progress, 100.);
        remove = Some(job.id.clone());
        let stream = ui::service::download_stream(server, job).unwrap();
        let StreamSource::Url { url } = stream.source.clone() else {
            panic!("no stream URL")
        };
        assert!(allow_service(&url));
        drop(m);
        let data = IO.block_on(async {
            let client = reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap();
            client.get(url).send().await.unwrap().bytes().await.unwrap()
        });
        assert!(data.as_ref() == fixture);
        s.play(
            crate::playback::selection(stream, None, None),
            "Downloaded fixture".to_string(),
        );
    });
    wait(&mut rt, |s| {
        s.playing.as_ref().is_some_and(|p| {
            p.state.position.is_some_and(|t| t > 0.25) && p.pixels.size() == (320, 180)
        })
    });
    let sub = super::directory().join("live.srt");
    fs::write(&sub,b"1\n00:00:00,000 --> 00:00:00,750\nOpen scene\n\n2\n00:00:01,700 --> 00:00:02,500\nA later line\n").unwrap();
    rt.update(|s, _| {
        let p = s.playing.as_mut().unwrap();
        p.player.set_paused(true).unwrap();
        s.open_subtitle(&sub);
    });
    wait(&mut rt, |s| {
        s.playing
            .as_ref()
            .is_some_and(|p| p.state.paused && p.can_show_transcript())
    });
    rt.update(|s, _| s.popup("subtitles"));
    rt.frame(0.);
    rt.click("live-sync");
    wait(&mut rt, |s| {
        s.playing.as_ref().unwrap().transcript().is_some()
    });
    rt.frame(0.);
    rt.update(|s, _| {
        let p = s.playing.as_ref().unwrap();
        assert_eq!(p.transcript().unwrap().len(), 2);
        assert_eq!(&**p.matching_lines("later").as_ref().unwrap(), &[1]);
    });
    rt.click("caption-row-1");
    wait(&mut rt, |s| {
        s.playing
            .as_ref()
            .is_some_and(|p| (p.state.subtitle_delay - (p.position() - 1.7)).abs() < 0.02)
    });
    rt.update(|s, _| {
        s.close_player();
        s.core.send(
            Field::Server,
            Action::StreamingServer(ActionStreamingServer::RemoveDownload(
                remove.take().unwrap(),
            )),
        );
    });
    wait(&mut rt, |s| {
        s.core
            .read()
            .server
            .downloads
            .as_ref()
            .and_then(Loadable::ready)
            .is_some_and(Vec::is_empty)
    });
    serve.abort();
    drop(rt);
    super::finish();
    drop(TcpListener::bind("127.0.0.1:11470").unwrap());
}
