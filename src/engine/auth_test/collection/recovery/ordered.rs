//! Dependent edits must have the same effect whether the server accepted
//! the first request before a lost reply or never saw it.
use super::*;

pub(super) fn save(rt: &mut Runtime<State>) {
    rt.frame(0.);
    rt.click("resolve-addons");
    rt.frame(0.);
    rt.click("option-1");
    wait(rt, |s| !busy(s) && !s.core.addons_unsaved());
}

fn uninstall_after_upgrade(rt: &mut Runtime<State>, applied: bool) {
    let first = request_upgrade(rt, SET);
    manifest(rt);
    rt.click("addon-uninstall");
    if applied {
        *ACCEPTED.lock().unwrap() = Some(calls(first.from, SET)[0]["addons"].clone());
    }
    let from = REQUESTS.lock().unwrap().len();
    first.complete(false);
    wait(rt, |s| s.core.can_resolve_addons());
    rt.update(|s, _| assert!(!has(s, "profile.shared")));
    assert!(calls(from, SET).is_empty());
    save(rt);
    let writes = calls(from, SET);
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0]["addons"], json!([]));
    reset(rt);
}

fn uninstall_during_upgrade_read(rt: &mut Runtime<State>, result: Reply) {
    let read = request_upgrade(rt, GET);
    let from = read.from;
    manifest(rt);
    rt.click("addon-uninstall");
    assert!(calls(from, SET).is_empty());
    match result {
        Reply::Success => {
            let upgrade = Gate::next(SET);
            read.complete(true);
            upgrade.entered(rt);
            let sent = calls(from, SET)[0]["addons"].clone();
            assert_eq!(sent[0]["manifest"]["version"], "2.0.0");
            *ACCEPTED.lock().unwrap() = Some(sent);
            upgrade.complete(true);
            wait(rt, |s| !busy(s));
            assert_eq!(calls(from, SET).len(), 2);
        }
        Reply::Rejected | Reply::Lost => {
            read.answer(result);
            wait(rt, |s| !busy(s) && s.core.read().ctx.profile.addons_locked);
            rt.frame(0.);
            rt.click("addons-sync");
            wait(rt, |s| s.core.can_resolve_addons());
            rt.update(|s, _| assert!(!has(s, "profile.shared")));
            assert!(calls(from, SET).is_empty());
            save(rt);
            assert_eq!(calls(from, SET).len(), 1);
        }
    }
    assert_eq!(calls(from, SET).last().unwrap()["addons"], json!([]));
    rt.update(|s, _| assert!(!has(s, "profile.shared") && !s.core.has_pending_addon_edits()));
    reset(rt);
}

fn changed_during_upgrade(rt: &mut Runtime<State>) {
    let read = request_upgrade(rt, GET);
    let from = read.from;
    manifest(rt);
    rt.click("addon-uninstall");
    read.complete(false);
    wait(rt, |s| !busy(s) && s.core.read().ctx.profile.addons_locked);
    let mut external = json!(test_addon());
    external["manifest"]["version"] = json!("3.0.0");
    external["flags"] = json!({"protected":false,"official":true});
    *ACCEPTED.lock().unwrap() = Some(json!([external]));
    rt.frame(0.);
    rt.click("addons-sync");
    wait(rt, |s| !busy(s) && !s.core.read().ctx.profile.addons_locked);
    rt.update(|s, _| {
        let m = s.core.read();
        assert_eq!(
            m.ctx.profile.addons[0].manifest.version.to_string(),
            "3.0.0"
        );
        assert!(!s.core.has_pending_addon_edits());
    });
    assert!(calls(from, SET).is_empty());
    reset(rt);
}

fn install_in_order(rt: &mut Runtime<State>, accepted: bool) {
    let first = Gate::next(SET);
    let mut addon = test_addon();
    addon.transport_url = "https://profiles.invalid/first/manifest.json"
        .parse()
        .unwrap();
    addon.manifest.id = "profile.first".into();
    rt.update(|s, _| s.core.account(ActionCtx::InstallAddon(addon)));
    first.entered(rt);
    install(rt, false);
    if accepted {
        *ACCEPTED.lock().unwrap() = Some(calls(first.from, SET)[0]["addons"].clone());
    }
    let from = REQUESTS.lock().unwrap().len();
    first.complete(accepted);
    if accepted {
        wait(rt, |s| !busy(s));
    } else {
        wait(rt, |s| s.core.can_resolve_addons());
        assert!(calls(from, SET).is_empty());
        save(rt);
    }
    let writes = calls(from, SET);
    assert_eq!(writes.len(), 1);
    let ids = writes[0]["addons"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["manifest"]["id"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(ids, ["example.fixture", "profile.first", "profile.shared"]);
    rt.update(|s, _| assert!(!s.core.has_pending_addon_edits()));
    reset(rt);
}

fn legacy_removal(rt: &mut Runtime<State>) {
    use crate::engine::{drafts::SavedProfile, storage::store};
    let from = REQUESTS.lock().unwrap().len();
    rt.update(|s, _| {
        let mut saved = json!(s.core.read().ctx.profile);
        let url = saved["addons"][0]["transportUrl"].clone();
        saved["addons"] = json!([]);
        saved["runePendingAddons"] = json!({"fixture-user":[{"url":url, "desired":null}]});
        let profile: SavedProfile = serde_json::from_value(saved).unwrap();
        store().drafts.restore(profile.pending);
        s.core.account(ActionCtx::PullAddonsFromAPI);
    });
    wait(rt, |s| {
        s.core.can_resolve_addons() && !has(s, "example.fixture")
    });
    assert!(calls(from, SET).is_empty());
    save(rt);
    assert_eq!(calls(from, SET)[0]["addons"], json!([]));
    reset(rt);
}

fn restore_early_removal(rt: &mut Runtime<State>) {
    use crate::engine::{drafts::SavedProfile, storage::store};
    let next = json!(test_addon());
    let mut old = next.clone();
    old["manifest"]["version"] = json!("1.0.0");
    *ACCEPTED.lock().unwrap() = Some(json!([old]));
    let from = REQUESTS.lock().unwrap().len();
    rt.update(|s, _| {
        let mut profile = json!(s.core.read().ctx.profile);
        profile["runePendingAddons"] = json!({"fixture-user":[
            {"url":old["transportUrl"], "previous":old, "desired":next},
            {"url":old["transportUrl"], "previous":old, "desired":null}
        ]});
        let saved: SavedProfile = serde_json::from_value(profile).unwrap();
        store().drafts.restore(saved.pending);
        s.core.account(ActionCtx::PullAddonsFromAPI);
    });
    wait(rt, |s| s.core.can_resolve_addons());
    assert!(calls(from, SET).is_empty());
    rt.update(|s, _| s.go(Page::Addons));
    save(rt);
    assert_eq!(calls(from, SET)[0]["addons"], json!([]));
    reset(rt);
}

fn rejected_upgrade_does_not_cancel_removal(rt: &mut Runtime<State>) {
    let read = Gate::next(GET);
    let from = read.from;
    rt.update(|s, _| s.core.account(ActionCtx::PullAddonsFromAPI));
    read.entered(rt);
    rt.update(|s, _| {
        let before = s.core.read().ctx.profile.addons[0].clone();
        let mut invalid = before.clone();
        invalid.manifest.version.major += 1;
        invalid.manifest.behavior_hints.configuration_required = true;
        s.core.account(ActionCtx::UpgradeAddon(invalid));
        s.core.account(ActionCtx::UninstallAddon(before));
    });
    read.complete(true);
    wait(rt, |s| !busy(s));
    let writes = calls(from, SET);
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0]["addons"], json!([]));
    reset(rt);
}

fn reinstall_after_uncertain_removal(rt: &mut Runtime<State>) {
    let mut old = json!(test_addon());
    old["manifest"]["version"] = json!("1.0.0");
    *ACCEPTED.lock().unwrap() = Some(json!([old]));
    switch(rt, false, false);
    wait(rt, |s| !busy(s) && has(s, "profile.shared"));
    let upload = Gate::next(SET);
    manifest(rt);
    rt.click("addon-uninstall");
    upload.entered(rt);
    install(rt, false);
    upload.complete(false);
    wait(rt, |s| s.core.can_resolve_addons());

    switch(rt, true, false);
    wait(rt, |s| !busy(s));
    let change = admin_removal(rt, false);
    let from = change.from;
    change.answer(Reply::Lost);
    wait(rt, |s| !busy(s));
    // The server still contains v1. The first recovered edit removes it
    // locally, which must not be confused with the administrator's request.
    switch(rt, false, false);
    wait(rt, |s| !busy(s));
    assert!(calls(from, SET).is_empty());
    rt.update(|s, _| {
        assert!(s.core.can_resolve_addons());
        s.go(Page::Addons);
    });
    save(rt);
    let writes = calls(from, SET);
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0]["addons"][0]["manifest"]["version"], "2.0.0");
    reset(rt);
    switch(rt, true, false);
    wait(rt, |s| !busy(s));
}

pub(super) fn exercise(rt: &mut Runtime<State>) {
    uninstall_during_upgrade_read(rt, Reply::Lost);
    uninstall_during_upgrade_read(rt, Reply::Rejected);
    uninstall_during_upgrade_read(rt, Reply::Success);
    changed_during_upgrade(rt);
    reinstall_after_uncertain_removal(rt);
    restore_early_removal(rt);
    rejected_upgrade_does_not_cancel_removal(rt);
    for accepted in [false, true] {
        uninstall_after_upgrade(rt, accepted);
        install_in_order(rt, accepted);
    }
    legacy_removal(rt);
}
