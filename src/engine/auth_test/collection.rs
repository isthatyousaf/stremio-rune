//! Delay individual responses at the HTTP boundary. Never let a later call
//! consume the gate for an earlier request, even on the same profile.
mod recovery;

use super::{REQUESTS, wait};
use crate::{Page, State, engine::Field};
use rune::{Runtime, SecretInput};
use serde_json::{Value, json};
use std::sync::{
    Mutex,
    atomic::{AtomicBool, AtomicU32, Ordering},
};
use stremio_core::{
    runtime::msg::{Action, ActionCtx, ActionProfilesManager, ImportAccountTarget},
    types::{addon::Descriptor, api::AuthRequest},
};
use tokio::sync::oneshot;
use url::Url;

const GET: &str = "/api/addonCollectionGet";
const SET: &str = "/api/addonCollectionSet";
const TRAKT: &str = "/trakt/addon/fixture-user/manifest.json";
static PROGRESS: AtomicU32 = AtomicU32::new(16);
static EDITABLE: AtomicBool = AtomicBool::new(false);
static REMOTE_CHANGE: AtomicBool = AtomicBool::new(false);
static ACCEPTED: Mutex<Option<Value>> = Mutex::new(None);
static NEXT: Mutex<Option<(&'static str, oneshot::Receiver<Reply>)>> = Mutex::new(None);

enum Reply {
    Success,
    Rejected,
    Lost,
}

pub(super) fn library_reply(path: &str, body: &Value) -> Value {
    let secondary = body["authKey"] == "session-second";
    let id = if secondary {
        "sample:second"
    } else {
        "sample:one"
    };
    let seconds = if secondary {
        24
    } else {
        PROGRESS.load(Ordering::SeqCst)
    };
    let offset = seconds * 1000;
    let modified = chrono::DateTime::parse_from_rfc3339(super::NOW).unwrap()
        + chrono::Duration::seconds(i64::from(seconds));
    if path == "/api/datastoreMeta" {
        return json!([[id, modified.timestamp_millis()]]);
    }
    if body["all"] != true
        && !body["ids"]
            .as_array()
            .is_some_and(|ids| ids.iter().any(|item| item == id))
    {
        // A player can request a single title that is absent from this account.
        return json!([]);
    }
    json!([{
        "_id":id, "type":"movie", "name":"Saved movie", "_mtime":modified, "removed":false, "temp":false,
        "state":{"timeWatched":offset, "timeOffset":offset, "overallTimeWatched":offset,
            "timesWatched":0, "flaggedWatched":0, "duration":220000, "video_id":id}
    }])
}

pub(super) fn second_editable() -> bool {
    EDITABLE.load(Ordering::SeqCst)
}

pub(super) async fn intercept(url: &Url) -> Option<Value> {
    if url.host_str() == Some("www.strem.io") && url.path() == TRAKT {
        return Some(json!({"id":"org.fixture.trakt","version":"1.0.0",
            "name":"Trakt","types":["movie"],"resources":["catalog"],"catalogs":[]}));
    }
    let gate = NEXT
        .lock()
        .unwrap()
        .take_if(|(path, _)| url.path() == *path);
    if let Some((_, release)) = gate {
        match release.await.ok()? {
            Reply::Success => {}
            Reply::Rejected => {
                return Some(json!({"error":{"code":1000,"message":"Synthetic save failure"}}));
            }
            // No usable API envelope, just like a broken connection after
            // the server may already have applied the write.
            Reply::Lost => return Some(Value::Null),
        }
    }
    if url.path() == GET
        && let Some(addons) = ACCEPTED.lock().unwrap().as_ref()
    {
        return Some(json!({"result":{"lastModified":super::NOW,"addons":addons}}));
    }
    if url.path() == GET && REMOTE_CHANGE.load(Ordering::SeqCst) {
        return Some(json!({"result":{"lastModified":super::NOW,"addons":[{
            "transportUrl":"https://addon.invalid/other/manifest.json",
            "manifest":{"id":"other.device","name":"Changed elsewhere","version":"1.0.0",
                "types":["movie"],"resources":["stream"],"catalogs":[]}
        }]}}));
    }
    None
}

struct Gate {
    from: usize,
    path: &'static str,
    release: oneshot::Sender<Reply>,
}

impl Gate {
    fn next(path: &'static str) -> Self {
        let (release, reply) = oneshot::channel();
        let from = REQUESTS.lock().unwrap().len();
        assert!(NEXT.lock().unwrap().replace((path, reply)).is_none());
        Self {
            from,
            path,
            release,
        }
    }

    fn entered(&self, rt: &mut Runtime<State>) {
        wait(rt, |_| {
            NEXT.lock().unwrap().is_none() && !calls(self.from, self.path).is_empty()
        });
    }

    fn complete(self, ok: bool) {
        self.answer(if ok { Reply::Success } else { Reply::Rejected });
    }

    fn answer(self, reply: Reply) {
        assert!(self.release.send(reply).is_ok(), "request still pending");
    }
}

fn calls(from: usize, path: &str) -> Vec<Value> {
    REQUESTS.lock().unwrap()[from..]
        .iter()
        .filter(|(url, _)| url.ends_with(path))
        .map(|(_, body)| body.clone())
        .collect()
}

fn test_addon() -> Descriptor {
    serde_json::from_value(json!({
        "transportUrl":"https://profiles.invalid/new/manifest.json",
        "manifest":{"id":"profile.shared","version":"2.0.0","name":"Profile addon",
                    "types":["movie"],"resources":["stream"],"catalogs":[]}
    }))
    .unwrap()
}

fn has(s: &State, id: &str) -> bool {
    s.core
        .read()
        .ctx
        .profile
        .addons
        .iter()
        .any(|a| a.manifest.id == id)
}

fn switch(rt: &mut Runtime<State>, primary: bool, link: bool) {
    rt.update(|s, tx| {
        s.session.locked = primary;
        s.show(Page::Profiles);
        if link {
            s.open_link(test_addon().transport_url.as_str());
        }
        let id = if primary { "fixture-user" } else { "second" };
        s.select_profile(id.to_owned().try_into().unwrap(), tx);
        if primary {
            s.account.password = SecretInput::new("9672".to_owned());
            s.switch_profile();
        }
        assert!(s.account.waiting);
    });
    wait(rt, |s| !s.account.waiting && !s.session.locked);
}

pub(super) fn rejected_secondary_edit(rt: &mut Runtime<State>) {
    const SECONDARY: &str = "/api/premiumPrefs/setProfileAddons";
    let failed = Gate::next(SECONDARY);
    let from = failed.from;
    rt.update(|s, _| {
        let profile_id = s.core.read().profiles.profiles[1].id.clone();
        s.core.send(
            Field::Profiles,
            Action::ProfilesManager(ActionProfilesManager::InstallAddonForProfile {
                profile_id,
                addon: test_addon(),
            }),
        );
    });
    failed.entered(rt);
    failed.complete(false);
    wait(rt, |s| !busy(s));
    rt.update(|s, _| {
        let model = s.core.read();
        let target = &model.profiles.profiles[1];
        assert!(
            !target.addons.as_ref().is_some_and(|addons| addons
                .iter()
                .any(|addon| addon.manifest.id == "profile.shared")),
            "secondary profile retained a rejected install"
        );
        assert!(!s.core.addons_unsaved());
    });
    wait(rt, |s| s.core.read().profiles.profiles[1].addons.is_some());
    assert!(calls(from, SET).is_empty());
    assert_eq!(calls(from, SECONDARY).len(), 1);
}

fn initial_load(rt: &mut Runtime<State>) {
    let pending = Gate::next(GET);
    switch(rt, true, true);
    pending.entered(rt);
    wait(rt, |s| {
        s.page == Page::Addons
            && s.core
                .read()
                .addon
                .remote_addon
                .as_ref()
                .is_some_and(|d| d.content.is_ready())
    });
    rt.frame(0.);
    let ui = rt.accessibility_json().to_string();
    assert!(
        !ui.contains("addon-install"),
        "Install enabled before the profile loaded"
    );
    let from = pending.from;
    assert!(calls(from, SET).is_empty());
    pending.complete(true);
    wait(rt, |s| has(s, "example.fixture"));
    rt.frame(0.);
    rt.click("addon-trust");
    rt.frame(0.);
    rt.click("addon-install");
    wait(rt, |s| !calls(from, SET).is_empty() && !busy(s));
    assert_merged(from, "example.fixture", "profile.shared");
}

fn busy(s: &State) -> bool {
    s.core.inner.addons().busy()
}

fn assert_merged(from: usize, original: &str, added: &str) {
    let writes = calls(from, SET);
    assert_eq!(writes.len(), 1);
    let items = writes[0]["addons"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["manifest"]["id"], original);
    assert_eq!(items[1]["manifest"]["id"], added);
}

fn trakt_while_refreshing(rt: &mut Runtime<State>) {
    let pending = Gate::next(GET);
    let from = pending.from;
    rt.update(|s, _| s.core.sync());
    pending.entered(rt);
    rt.update(|s, _| s.core.account(ActionCtx::InstallTraktAddon));
    wait(rt, |s| {
        !calls(from, TRAKT).is_empty() && s.core.read().ctx.trakt_addon.is_none()
    });
    assert!(calls(from, SET).is_empty());
    rt.update(|s, _| assert!(!has(s, "org.fixture.trakt")));
    pending.complete(true);
    wait(rt, |s| has(s, "org.fixture.trakt") && !busy(s));
    assert_merged(from, "example.fixture", "org.fixture.trakt");
}

fn current_profile_import(rt: &mut Runtime<State>) {
    let pending = Gate::next(GET);
    let from = pending.from;
    rt.update(|s, _| {
        let profile_id = s.core.read().ctx.profile.uid().unwrap();
        let source = AuthRequest::Login {
            email: "source@example.invalid".into(),
            password: "local-test".into(),
            facebook: false,
        };
        s.core.send(
            Field::Profiles,
            Action::ProfilesManager(ActionProfilesManager::ImportAccount {
                source,
                target: ImportAccountTarget::Existing { profile_id },
            }),
        );
    });
    pending.entered(rt);
    rt.update(|s, _| {
        assert!(s.core.addons_loading());
        s.core.account(ActionCtx::InstallAddon(test_addon()));
        s.core.sync();
        assert!(!has(s, "profile.shared"));
    });
    assert!(calls(from, SET).is_empty());
    REMOTE_CHANGE.store(true, Ordering::SeqCst);
    pending.complete(true);
    wait(rt, |s| has(s, "profile.shared") && !busy(s));
    REMOTE_CHANGE.store(false, Ordering::SeqCst);
    assert_merged(from, "other.device", "profile.shared");
    assert_eq!(calls(from, GET).len(), 1);
}

fn crossed_acknowledgements(rt: &mut Runtime<State>) {
    let old = Gate::next(SET);
    rt.update(|s, _| s.core.account(ActionCtx::PushAddonsToAPI));
    old.entered(rt);
    let loading = Gate::next(GET);
    let from = loading.from;
    switch(rt, false, false);
    loading.entered(rt);
    rt.update(|s, _| {
        assert!(s.core.addons_loading());
        s.core.account(ActionCtx::InstallAddon(test_addon()));
        s.core.account(ActionCtx::PushAddonsToAPI);
        assert!(!has(s, "profile.shared"));
    });
    loading.complete(false);
    wait(rt, |s| s.core.read().ctx.profile.addons_locked && !busy(s));
    rt.update(|s, _| s.core.account(ActionCtx::PullAddonsFromAPI));
    wait(rt, |s| has(s, "example.fixture") && !busy(s));
    assert!(
        calls(from, SET).is_empty(),
        "an edit queued on a failed load must never run"
    );
    let current = Gate::next(SET);
    rt.update(|s, _| {
        let addon = s.core.read().ctx.profile.addons[0].clone();
        s.core.account(ActionCtx::UninstallAddon(addon));
    });
    current.entered(rt);
    assert_eq!(calls(from, SET)[0]["authKey"], "session-second");
    old.complete(true);
    // Leave time for the older response while the second request is held.
    // The unit test also injects these exact responses in a fixed order.
    let barrier = Gate::next("/api/getUser");
    rt.update(|s, _| s.core.sync());
    barrier.entered(rt);
    barrier.complete(true);
    rt.update(|s, _| assert!(busy(s)));
    current.complete(false);
    wait(rt, |s| s.core.can_resolve_addons());
    let after = REQUESTS.lock().unwrap().len();
    rt.update(|s, _| {
        s.core.sync();
        assert!(s.core.read().ctx.profile.addons.is_empty());
    });
    wait(rt, |_| !calls(after, "/api/getUser").is_empty());
    assert!(calls(after, GET).is_empty());
    // A generic refresh can never discard changes. Only the explicit
    // discard action permits replacing the unconfirmed list.
    rt.update(|s, _| {
        s.core.account(ActionCtx::PullAddonsFromAPI);
        assert!(s.core.can_resolve_addons());
        s.core.discard_addon_changes();
    });
    wait(rt, |s| has(s, "example.fixture") && !busy(s));
    switch(rt, true, false);
    wait(rt, |s| has(s, "example.fixture") && !busy(s));
}

fn failed_resolve_keeps_the_change(rt: &mut Runtime<State>) {
    let upload = Gate::next(SET);
    rt.update(|s, _| s.core.account(ActionCtx::InstallAddon(test_addon())));
    upload.entered(rt);
    upload.complete(false);
    wait(rt, |s| s.core.can_resolve_addons());
    for save in [true, false] {
        let refresh = Gate::next(GET);
        let from = refresh.from;
        rt.update(|s, _| {
            if save {
                s.core.account(ActionCtx::PushAddonsToAPI);
            } else {
                s.core.discard_addon_changes();
            }
        });
        refresh.entered(rt);
        refresh.complete(false);
        wait(rt, |s| s.core.read().ctx.profile.addons_locked && !busy(s));
        rt.update(|s, _| {
            assert!(has(s, "profile.shared"));
            // A retry is a read. It must not repeat the previous save or discard.
            s.core.account(ActionCtx::PullAddonsFromAPI);
        });
        wait(rt, |s| {
            s.core.can_resolve_addons() && !s.core.read().ctx.profile.addons_locked
        });
        rt.update(|s, _| assert!(has(s, "profile.shared")));
        assert!(calls(from, SET).is_empty());
    }
    rt.update(|s, _| s.core.discard_addon_changes());
    wait(rt, |s| {
        !busy(s) && !has(s, "profile.shared") && !s.core.addons_unsaved()
    });
}

fn incremental_after_failure(rt: &mut Runtime<State>) {
    let failed = Gate::next(SET);
    rt.update(|s, _| {
        let addon = s.core.read().ctx.profile.addons[0].clone();
        s.core.account(ActionCtx::UninstallAddon(addon));
    });
    failed.entered(rt);
    failed.complete(false);
    wait(rt, |s| s.core.can_resolve_addons());
    let from = REQUESTS.lock().unwrap().len();
    rt.update(|s, _| {
        s.core
            .account(ActionCtx::InstallAddonAllProfiles(test_addon()))
    });
    wait(rt, |s| !busy(s) && has(s, "profile.shared"));
    assert!(calls(from, SET)[0]["addAddon"].is_object());
    rt.update(|s, _| {
        assert!(
            s.core.can_resolve_addons(),
            "a delta cannot acknowledge an earlier full-list edit"
        );
        s.core.sync();
    });
    wait(rt, |_| !calls(from, "/api/getUser").is_empty());
    assert!(calls(from, GET).is_empty());
    rt.update(|s, _| {
        assert!(!has(s, "example.fixture"));
        s.core.discard_addon_changes();
    });
    wait(rt, |s| has(s, "example.fixture") && !busy(s));
}

fn changed_elsewhere(rt: &mut Runtime<State>) {
    let from = REQUESTS.lock().unwrap().len();
    REMOTE_CHANGE.store(true, Ordering::SeqCst);
    rt.update(|s, _| s.core.account(ActionCtx::InstallAddon(test_addon())));
    wait(rt, |s| !busy(s) && has(s, "profile.shared"));
    REMOTE_CHANGE.store(false, Ordering::SeqCst);
    assert_merged(from, "other.device", "profile.shared");
}

fn library_refresh(rt: &mut Runtime<State>) {
    let offset = |s: &State, id: &str| {
        s.core
            .read()
            .ctx
            .library
            .items
            .get(id)
            .map(|item| item.state.time_offset)
    };
    wait(rt, |s| offset(s, "sample:one") == Some(16000));
    let from = REQUESTS.lock().unwrap().len();
    PROGRESS.store(67, Ordering::SeqCst);
    rt.update(|s, _| {
        s.focus_sync = Default::default();
        s.window_focus(false);
        s.window_focus(true);
    });
    wait(rt, |s| offset(s, "sample:one") == Some(67000));
    assert_eq!(
        calls(from, "/api/datastoreGet")[0]["ids"],
        json!(["sample:one"])
    );
    assert!(calls(from, "/api/datastorePut").is_empty());

    // The former profile's download completes while the second is active.
    let late = Gate::next("/api/datastoreGet");
    PROGRESS.store(92, Ordering::SeqCst);
    rt.update(|s, _| s.core.account(ActionCtx::SyncLibraryWithAPI));
    late.entered(rt);
    switch(rt, false, false);
    wait(rt, |s| {
        offset(s, "sample:second") == Some(24000) && !busy(s)
    });
    late.complete(true);
    let sent = REQUESTS.lock().unwrap().len();
    rt.update(|s, _| {
        s.core.account(ActionCtx::LibraryItemMarkAsWatched {
            id: "sample:second".into(),
            is_watched: true,
        })
    });
    wait(rt, |_| !calls(sent, "/api/datastorePut").is_empty());
    let upload = &calls(sent, "/api/datastorePut")[0];
    assert_eq!(upload["authKey"], "session-second");
    assert_eq!(upload["changes"][0]["_id"], "sample:second");
    assert_eq!(upload["changes"][0]["state"]["timesWatched"], 1);
    rt.update(|s, _| assert!(offset(s, "sample:one").is_none()));
    switch(rt, true, false);
    wait(rt, |s| offset(s, "sample:one") == Some(92000) && !busy(s));
    rt.update(|s, _| assert!(offset(s, "sample:second").is_none()));

    // A PIN unlock can issue the same auth key for the same profile.
    // Give the old reply a newer timestamp, so Core's normal timestamp and
    // account checks alone cannot protect the newly unlocked session.
    let old = Gate::next("/api/datastoreGet");
    let from = old.from;
    PROGRESS.store(104, Ordering::SeqCst);
    rt.update(|s, _| s.core.account(ActionCtx::SyncLibraryWithAPI));
    old.entered(rt);
    PROGRESS.store(129, Ordering::SeqCst);
    switch(rt, true, false);
    wait(rt, |s| offset(s, "sample:one") == Some(129000) && !busy(s));
    let reads = calls(from, "/api/datastoreGet");
    assert_eq!(reads.len(), 2);
    assert_eq!(reads[0]["authKey"], reads[1]["authKey"]);
    let mut before = 0;
    rt.update(|s, _| before = s.core.inner.library_replies.get());
    PROGRESS.store(141, Ordering::SeqCst);
    old.complete(true);
    wait(rt, |s| s.core.inner.library_replies.get() > before);
    rt.update(|s, _| assert_eq!(offset(s, "sample:one"), Some(129000)));
}

pub(super) fn exercise(rt: &mut Runtime<State>) {
    EDITABLE.store(true, Ordering::SeqCst);
    initial_load(rt);
    trakt_while_refreshing(rt);
    current_profile_import(rt);
    crossed_acknowledgements(rt);
    failed_resolve_keeps_the_change(rt);
    incremental_after_failure(rt);
    changed_elsewhere(rt);
    library_refresh(rt);
    recovery::exercise(rt);
}

// Run in separate processes with the real keyring and synthetic Stremio API.
// Each phase gets a fresh Core instance, worker pool, storage and event queue.
#[test]
#[ignore = "requires a disposable Linux Secret Service, run tests/keyring.sh"]
fn restart_with_a_pending_upload() {
    use super::{Engine, platform, storage, ui};
    use std::{path::PathBuf, sync::Arc};
    use stremio_core::constants::PROFILE_STORAGE_KEY;
    let root = PathBuf::from(std::env::var_os("RUNE_TEST_BUS_ROOT").expect("use tests/keyring.sh"));
    assert!(root.starts_with(std::env::temp_dir()));
    assert_eq!(
        std::env::var("DBUS_SESSION_BUS_ADDRESS").unwrap(),
        format!("unix:path={}/bus", root.display())
    );
    assert_eq!(dirs::data_local_dir().unwrap(), root.join("data"));
    assert_eq!(dirs::home_dir().unwrap(), root.join("home"));
    let phase = std::env::var("RUNE_TEST_PHASE").unwrap();
    EDITABLE.store(true, Ordering::SeqCst);
    REMOTE_CHANGE.store(phase == "restore-draft", Ordering::SeqCst);
    let engine = Engine::start(false).unwrap();
    if phase == "already-accepted" {
        // The server applied the change before the reply was lost. Core
        // sees the same list as the one it had cached when closing.
        *ACCEPTED.lock().unwrap() = Some(json!(engine.read().ctx.profile.addons));
    }
    let state = State::new(engine, Arc::new(|| {}), false);
    let mut rt = Runtime::new(state, ui::view, (1280., 800.), rune::Env::new(true, 1.));
    let saved = || {
        platform::drain();
        let data = storage::store().read(PROFILE_STORAGE_KEY).unwrap().unwrap();
        serde_json::from_slice::<Value>(&data).unwrap()
    };
    let marker = root.join("data/stremio-rune/profile.json");
    match phase.as_str() {
        "pending" | "pending-read" | "pending-all" | "library-offline" | "pending-shared"
        | "pending-managed" | "position-save" => {
            rt.update(|s, _| {
                s.go(Page::Login);
                s.account.email.replace_text("demo@example.invalid");
                s.account.password = SecretInput::new("local-test".to_owned());
                s.login();
            });
            wait(&mut rt, |s| has(s, "example.fixture") && !s.account.waiting);
            if matches!(phase.as_str(), "pending-shared" | "pending-managed") {
                super::PREVIEW_FAILED.store(true, Ordering::SeqCst);
                let update = recovery::start_admin_removal(&mut rt, phase == "pending-shared");
                let stored = saved();
                assert!(stored["runePendingAddons"]["second"].is_array());
                drop(rt);
                drop(update);
                return;
            }
            if phase == "position-save" {
                super::history::save_paused_position(&mut rt);
                return;
            }
            if phase == "library-offline" {
                let request = Gate::next("/api/datastorePut");
                rt.update(|s, _| {
                    s.core.account(ActionCtx::LibraryItemMarkAsWatched {
                        id: "sample:one".into(),
                        is_watched: true,
                    })
                });
                request.entered(&mut rt);
                request.complete(false);
                wait(&mut rt, |s| {
                    s.toast
                        .as_ref()
                        .is_some_and(|(msg, _)| msg.contains("Synthetic save failure"))
                });
                rt.update(|s, _| {
                    assert_eq!(
                        s.core.read().ctx.library.items["sample:one"]
                            .state
                            .times_watched,
                        1
                    )
                });
                platform::drain();
                return;
            }
            let step = if phase == "pending-read" { GET } else { SET };
            let request = Gate::next(step);
            rt.update(|s, _| {
                s.core.account(if phase == "pending-all" {
                    ActionCtx::InstallAddonAllProfiles(test_addon())
                } else {
                    ActionCtx::InstallAddon(test_addon())
                })
            });
            request.entered(&mut rt);
            if phase == "pending-read" {
                assert!(calls(request.from, SET).is_empty());
            } else {
                assert_eq!(
                    calls(request.from, SET)[0]["addAddon"].is_object(),
                    phase == "pending-all"
                );
            }
            let stored = saved();
            assert!(stored["runePendingAddons"]["fixture-user"].is_array());
            assert_eq!(std::fs::read(marker).unwrap(), b"keyring-v1");
            // Exit before the server response reaches the app.
            drop(rt);
            drop(request);
        }
        "already-accepted" => {
            wait(&mut rt, |s| !busy(s));
            rt.update(|s, _| assert!(!s.core.addons_unsaved() && has(s, "profile.shared")));
            assert!(calls(0, SET).is_empty());
            assert!(
                saved().get("runePendingAddons").is_none(),
                "confirmed edit still in keyring"
            );
        }
        "restore-draft" => {
            wait(&mut rt, |s| s.core.can_resolve_addons());
            switch(&mut rt, true, false);
            wait(&mut rt, |s| {
                s.core.can_resolve_addons() && has(s, "other.device") && has(s, "profile.shared")
            });
            switch(&mut rt, false, false);
            wait(&mut rt, |s| !busy(s) && has(s, "other.device"));
            rt.update(|s, _| assert!(!has(s, "profile.shared") && !s.core.addons_unsaved()));
            switch(&mut rt, true, false);
            wait(&mut rt, |s| {
                s.core.can_resolve_addons() && has(s, "profile.shared")
            });
            rt.update(|s, _| {
                assert!(!has(s, "example.fixture"));
                s.go(Page::Addons);
            });
            rt.frame(0.);
            assert!(
                calls(0, SET).is_empty(),
                "opening the draft must never upload it"
            );
            rt.click("resolve-addons");
            rt.frame(0.);
            let from = REQUESTS.lock().unwrap().len();
            rt.click("option-1");
            wait(&mut rt, |s| !busy(s) && !s.core.addons_unsaved());
            assert_eq!(calls(from, GET).len(), 1);
            assert_merged(from, "other.device", "profile.shared");
            assert!(saved().get("runePendingAddons").is_none());
            assert_eq!(std::fs::read(marker).unwrap(), b"keyring-v1");
        }
        "restore-admin" => {
            wait(&mut rt, |s| !busy(s) && has(s, "example.fixture"));
            switch(&mut rt, false, false);
            wait(&mut rt, |s| !busy(s));
            rt.update(|s, _| {
                assert!(
                    !has(s, "profile.shared"),
                    "restart restored an install superseded by an administrator"
                );
                assert!(!has(s, "example.fixture") && s.core.can_resolve_addons());
                s.core.discard_addon_changes();
            });
            wait(&mut rt, |s| !busy(s) && has(s, "example.fixture"));
            assert!(calls(0, SET).is_empty());
            assert!(calls(0, "/api/premiumPrefs/setProfileAddons").is_empty());
            rt.update(|s, _| s.logout());
            wait(&mut rt, |s| {
                !s.account.waiting && s.core.read().ctx.profile.auth.is_none()
            });
            assert!(saved()["auth"].is_null());
        }
        "after-save" | "library-retry" | "position-recover" => {
            wait(&mut rt, |s| !busy(s) && has(s, "example.fixture"));
            if phase != "after-save" {
                wait(&mut rt, |_| !calls(0, "/api/datastorePut").is_empty());
                let writes = calls(0, "/api/datastorePut");
                assert_eq!(writes.len(), 1);
                assert_eq!(writes[0]["authKey"], "demo-session");
                let changes = writes[0]["changes"].as_array().unwrap();
                assert_eq!(changes.len(), 1);
                assert_eq!(changes[0]["_id"], "sample:one");
                let state = &changes[0]["state"];
                if phase == "position-recover" {
                    assert_eq!(state["timeOffset"], 80_000);
                    assert_eq!(state["timeWatched"], 16_000);
                    assert_eq!(state["timesWatched"], 0);
                } else {
                    assert_eq!(state["timesWatched"], 1);
                }
            }
            assert!(calls(0, SET).is_empty());
            rt.update(|s, _| {
                assert!(!s.core.addons_unsaved() && !has(s, "profile.shared"));
                s.logout();
            });
            wait(&mut rt, |s| {
                !s.account.waiting && s.core.read().ctx.profile.auth.is_none()
            });
            assert!(saved()["auth"].is_null());
            assert!(
                !std::fs::read_to_string(marker)
                    .unwrap()
                    .contains("profiles.invalid")
            );
        }
        _ => panic!("invalid test phase"),
    }
}
