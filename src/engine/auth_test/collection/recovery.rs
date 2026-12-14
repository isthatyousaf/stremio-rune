//! Confirm clicks in the actual manifest dialog while holding a specific
//! response. These cases need the same process as the signed-in UI fixture.
use super::*;

mod ordered;

fn manifest(rt: &mut Runtime<State>) {
    rt.update(|s, _| s.open_link(test_addon().transport_url.as_str()));
    wait(rt, |s| {
        s.page == Page::Addons
            && s.core
                .read()
                .addon
                .remote_addon
                .as_ref()
                .is_some_and(|a| a.content.is_ready())
    });
    rt.frame(0.);
}

fn install(rt: &mut Runtime<State>, all: bool) {
    manifest(rt);
    rt.click("addon-trust");
    rt.frame(0.);
    let shows_all = rt
        .accessibility_json()
        .to_string()
        .contains("addon-all-profiles");
    rt.update(|s, _| {
        let m = s.core.read();
        assert_eq!(
            shows_all,
            m.ctx.profile.auth.as_ref().unwrap().user.id.0 == "fixture-user"
        );
    });
    if all {
        rt.click("addon-all-profiles");
        rt.frame(0.);
    }
    rt.click("addon-install");
}

fn reset(rt: &mut Runtime<State>) {
    *ACCEPTED.lock().unwrap() = None;
    rt.update(|s, _| {
        if s.core.can_resolve_addons() {
            s.core.discard_addon_changes();
        } else {
            s.core.account(ActionCtx::PullAddonsFromAPI);
        }
    });
    wait(rt, |s| {
        !busy(s)
            && !s.core.addons_unsaved()
            && has(s, "example.fixture")
            && !has(s, "profile.shared")
    });
}

fn opposite_edits(rt: &mut Runtime<State>) {
    let first = Gate::next(SET);
    install(rt, false);
    first.entered(rt);
    let from = REQUESTS.lock().unwrap().len();
    manifest(rt);
    rt.click("addon-all-profiles");
    rt.frame(0.);
    rt.click("addon-uninstall");
    first.complete(false);
    wait(rt, |s| !busy(s));
    let writes = calls(from, SET);
    assert_eq!(writes.len(), 1);
    assert!(writes[0]["removeAddon"].is_string());
    rt.update(|s, _| {
        assert!(!has(s, "profile.shared"));
        assert!(
            !s.core.addons_unsaved(),
            "the newer removal acknowledged this URL"
        );
    });
}

fn two_edits(rt: &mut Runtime<State>, accept_first: bool) {
    let first = Gate::next(SET);
    rt.update(|s, _| {
        let addon = s.core.read().ctx.profile.addons[0].clone();
        s.core.account(ActionCtx::UninstallAddon(addon));
    });
    first.entered(rt);
    install(rt, false);
    let from = REQUESTS.lock().unwrap().len();
    if accept_first {
        *ACCEPTED.lock().unwrap() = Some(json!([]));
    }
    first.complete(accept_first);
    if !accept_first {
        wait(rt, |s| s.core.can_resolve_addons());
        assert!(
            calls(from, SET).is_empty(),
            "a failed write must wait for Resolve"
        );
        rt.update(|s, _| assert!(has(s, "profile.shared") && !has(s, "example.fixture")));
        rt.frame(0.);
        rt.click("resolve-addons");
        rt.frame(0.);
        rt.click("option-1");
    }
    wait(rt, |s| !busy(s) && !s.core.addons_unsaved());
    let saved = calls(from, SET);
    assert_eq!(saved.len(), 1);
    let addons = saved[0]["addons"].as_array().unwrap();
    assert_eq!(addons.len(), 1);
    assert_eq!(addons[0]["manifest"]["id"], "profile.shared");
    reset(rt);
}

fn leave_during_edit(rt: &mut Runtime<State>, path: &'static str, all: bool) {
    let pending = Gate::next(path);
    install(rt, all);
    pending.entered(rt);
    let from = REQUESTS.lock().unwrap().len();
    switch(rt, false, false);
    if all {
        wait(rt, |s| s.core.inner.addons().waiting_for_shared_write());
        pending.complete(false);
    } else {
        wait(rt, |s| !busy(s));
        pending.complete(path == GET);
    }
    wait(rt, |s| !busy(s));
    rt.update(|s, _| assert!(!has(s, "profile.shared") && !s.core.addons_unsaved()));
    switch(rt, true, false);
    wait(rt, |s| !busy(s));
    rt.update(|s, _| assert!(s.core.can_resolve_addons() && has(s, "profile.shared")));
    assert!(
        calls(from, SET).is_empty(),
        "switching must never resend an edit"
    );
    reset(rt);
}

fn failed_refresh(rt: &mut Runtime<State>) {
    let read = Gate::next(GET);
    let from = read.from;
    rt.update(|s, _| s.core.account(ActionCtx::PullAddonsFromAPI));
    read.entered(rt);
    install(rt, false);
    read.complete(false);
    wait(rt, |s| s.core.read().ctx.profile.addons_locked && !busy(s));
    rt.frame(0.);
    rt.click("addons-sync");
    wait(rt, |s| {
        s.core.can_resolve_addons() && has(s, "profile.shared")
    });
    assert!(calls(from, SET).is_empty());
    rt.frame(0.);
    rt.click("resolve-addons");
    rt.frame(0.);
    rt.click("option-1");
    wait(rt, |s| !busy(s) && !s.core.addons_unsaved());
    assert_merged(from, "example.fixture", "profile.shared");
    reset(rt);
}

fn request_upgrade(rt: &mut Runtime<State>, hold: &'static str) -> Gate {
    let mut previous = json!(test_addon());
    previous["manifest"]["version"] = json!("1.0.0");
    previous["flags"] = json!({"protected":false, "official":true});
    *ACCEPTED.lock().unwrap() = Some(json!([previous]));
    rt.update(|s, _| s.core.account(ActionCtx::PullAddonsFromAPI));
    wait(rt, |s| !busy(s) && has(s, "profile.shared"));
    manifest(rt);
    rt.click("addon-trust");
    rt.frame(0.);
    let upload = Gate::next(hold);
    rt.click("addon-upgrade");
    upload.entered(rt);
    upload
}

fn upgrade(rt: &mut Runtime<State>) {
    let upload = request_upgrade(rt, SET);
    let from = upload.from;
    upload.complete(true);
    wait(rt, |s| !busy(s));
    assert_eq!(calls(from, GET).len(), 1);
    let writes = calls(from, SET);
    assert_eq!(writes.len(), 1);
    let next = &writes[0]["addons"][0];
    assert_eq!(next["manifest"]["version"], "2.0.0");
    assert_eq!(next["flags"]["official"], true);
    reset(rt);
}

fn already_upgraded(rt: &mut Runtime<State>) {
    let upload = Gate::next(SET);
    install(rt, false);
    upload.entered(rt);
    upload.complete(false);
    wait(rt, |s| s.core.can_resolve_addons());
    // The write reached the server, but a newer manifest replaced it before
    // Rune received confirmation. Resolving must never downgrade that copy.
    let mut newer = json!(test_addon());
    newer["manifest"]["version"] = json!("2.0.1");
    rt.update(|s, _| {
        *ACCEPTED.lock().unwrap() = Some(json!([s.core.read().ctx.profile.addons[0], newer]));
    });
    let from = REQUESTS.lock().unwrap().len();
    rt.frame(0.);
    rt.click("resolve-addons");
    rt.frame(0.);
    rt.click("option-1");
    wait(rt, |s| !busy(s) && !s.core.addons_unsaved());
    assert_eq!(calls(from, GET).len(), 1);
    assert!(calls(from, SET).is_empty());
    rt.update(|s, _| {
        let m = s.core.read();
        let addon = &m.ctx.profile.addons[1];
        assert_eq!(addon.manifest.version.to_string(), "2.0.1");
    });
    reset(rt);
}

fn protection_changed(rt: &mut Runtime<State>) {
    let snapshot = Gate::next(GET);
    install(rt, false);
    snapshot.entered(rt);
    let from = snapshot.from;
    let mut newer = json!(test_addon());
    newer["flags"] = json!({"protected":true,"official":true});
    newer["manifest"]["version"] = json!("3.0.0");
    rt.update(|s, _| {
        let m = s.core.read();
        *ACCEPTED.lock().unwrap() = Some(json!([m.ctx.profile.addons[0], newer]));
    });
    snapshot.complete(true);
    wait(rt, |s| !busy(s));
    assert!(calls(from, SET).is_empty());
    rt.update(|s, _| {
        let m = s.core.read();
        let addon = &m.ctx.profile.addons[1];
        assert!(addon.flags.protected && addon.flags.official);
        assert_eq!(addon.manifest.version.to_string(), "3.0.0");
        assert!(!s.core.addons_unsaved());
    });
    reset(rt);
}

enum Timing {
    BeforeSwitch,
    DuringRead,
    AfterRead { success: bool },
    LostBeforeSwitch,
    LostAfterRead,
}

pub(super) fn start_admin_removal(rt: &mut Runtime<State>, all: bool) -> Gate {
    // A removal and install are waiting on the secondary profile. An
    // administrator then removes the same URL. Only the unrelated edit
    // should still be available for recovery.
    switch(rt, false, false);
    wait(rt, |s| !busy(s) && has(s, "example.fixture"));
    let pending = Gate::next(SET);
    rt.update(|s, _| {
        let addon = s.core.read().ctx.profile.addons[0].clone();
        s.core.account(ActionCtx::UninstallAddon(addon));
    });
    pending.entered(rt);
    install(rt, false);
    pending.complete(false);
    wait(rt, |s| {
        s.core.can_resolve_addons() && has(s, "profile.shared")
    });
    *ACCEPTED.lock().unwrap() = Some(json!([test_addon()]));
    switch(rt, true, false);
    wait(rt, |s| !busy(s) && has(s, "profile.shared"));
    admin_removal(rt, all)
}

fn admin_removal(rt: &mut Runtime<State>, all: bool) -> Gate {
    let path = if all {
        SET
    } else {
        "/api/premiumPrefs/setProfileAddons"
    };
    let change = Gate::next(path);
    send_removal(rt, all);
    change.entered(rt);
    change
}

fn send_removal(rt: &mut Runtime<State>, all: bool) {
    rt.update(|s, _| {
        if all {
            s.core
                .account(ActionCtx::UninstallAddonAllProfiles(test_addon()));
        } else {
            s.core.send(
                Field::Profiles,
                Action::ProfilesManager(ActionProfilesManager::UninstallAddonForProfile {
                    profile_id: "second".to_string().try_into().unwrap(),
                    addon: test_addon(),
                }),
            );
        }
    });
}

fn remove_from_secondary(rt: &mut Runtime<State>, all: bool, timing: Timing) {
    let change = start_admin_removal(rt, all);
    let from = change.from;
    let path = change.path;
    *ACCEPTED.lock().unwrap() = None;
    match timing {
        Timing::BeforeSwitch | Timing::LostBeforeSwitch => {
            if matches!(timing, Timing::LostBeforeSwitch) {
                change.answer(Reply::Lost);
            } else {
                change.complete(true);
            }
            wait(rt, |s| !busy(s));
            switch(rt, false, false);
        }
        Timing::DuringRead => {
            let read = Gate::next(GET);
            switch(rt, false, false);
            read.entered(rt);
            change.complete(true);
            wait(rt, |s| {
                !crate::engine::storage::store()
                    .drafts
                    .awaiting_shared(&s.core.read().ctx.profile)
            });
            rt.update(|s, _| assert!(busy(s)));
            read.complete(true);
        }
        Timing::AfterRead { .. } | Timing::LostAfterRead => {
            switch(rt, false, false);
            wait(rt, |s| s.core.inner.addons().waiting_for_shared_write());
            rt.update(|s, _| assert!(!s.core.can_resolve_addons()));
            if let Timing::AfterRead { success } = timing {
                change.complete(success);
            } else {
                change.answer(Reply::Lost);
            }
        }
    }
    wait(rt, |s| !busy(s));
    assert_eq!(calls(from, path).len(), 1);
    assert_eq!(
        calls(from, GET).len(),
        if matches!(timing, Timing::BeforeSwitch | Timing::LostBeforeSwitch) {
            1
        } else {
            2
        }
    );
    rt.update(|s, _| {
        assert_eq!(
            has(s, "profile.shared"),
            matches!(timing, Timing::AfterRead { success: false }),
            "a rejected admin edit keeps the pending install, a confirmed removal supersedes it"
        );
        assert!(s.core.can_resolve_addons() && !has(s, "example.fixture"));
    });
    if matches!(timing, Timing::LostBeforeSwitch | Timing::LostAfterRead) {
        let from = REQUESTS.lock().unwrap().len();
        rt.update(|s, _| s.go(Page::Addons));
        ordered::save(rt);
        let writes = calls(from, SET);
        assert_eq!(writes.len(), 1);
        assert_eq!(writes[0]["addons"], json!([]));
    }
    reset(rt);
    switch(rt, true, false);
    wait(rt, |s| !busy(s) && has(s, "example.fixture"));
}

fn switch_without_drafts(rt: &mut Runtime<State>, all: bool, write_first: bool) {
    *ACCEPTED.lock().unwrap() = Some(json!([test_addon()]));
    rt.update(|s, _| s.core.account(ActionCtx::PullAddonsFromAPI));
    wait(rt, |s| !busy(s) && has(s, "profile.shared"));
    let change = admin_removal(rt, all);
    let from = change.from;
    let read = write_first.then(|| Gate::next(GET));
    switch(rt, false, false);
    if let Some(read) = &read {
        read.entered(rt);
    } else {
        wait(rt, |s| s.core.inner.addons().waiting_for_shared_write());
    }
    assert_eq!(calls(from, GET).len(), 1);
    rt.update(|s, _| {
        assert!(
            s.core.addons_loading(),
            "the first list predates the administrator change"
        );
        s.core.sync();
    });
    *ACCEPTED.lock().unwrap() = None;
    change.complete(true);
    if let Some(read) = read {
        wait(rt, |s| s.core.inner.addons().waiting_for_initial_read());
        read.complete(true);
    }
    wait(rt, |s| !busy(s));
    assert_eq!(calls(from, GET).len(), 2);
    rt.update(|s, _| {
        assert!(!has(s, "profile.shared") && has(s, "example.fixture"));
        assert!(!s.core.has_pending_addon_edits());
    });
    switch(rt, true, false);
    wait(rt, |s| !busy(s) && has(s, "example.fixture"));
}

fn return_to_admin(rt: &mut Runtime<State>, first_reply: Reply) {
    let first = start_admin_removal(rt, false);
    let from = first.from;
    let path = first.path;
    switch(rt, false, false);
    wait(rt, |s| s.core.inner.addons().waiting_for_shared_write());
    switch(rt, true, false);
    wait(rt, |s| s.core.inner.addons().waiting_for_shared_write());
    let retry = Gate::next(path);
    send_removal(rt, false);
    assert_eq!(calls(from, path).len(), 1);
    first.answer(first_reply);
    retry.entered(rt);
    assert_eq!(calls(from, path).len(), 2);
    retry.complete(false);
    wait(rt, |s| !busy(s));
    *ACCEPTED.lock().unwrap() = None;
    switch(rt, false, false);
    wait(rt, |s| !busy(s));
    rt.update(|s, _| {
        assert!(
            !has(s, "profile.shared"),
            "a rejected retry undid the first removal"
        );
        assert!(s.core.can_resolve_addons() && !has(s, "example.fixture"));
    });
    assert!(calls(from, SET).is_empty());
    reset(rt);
    switch(rt, true, false);
    wait(rt, |s| !busy(s) && has(s, "example.fixture"));
}

fn logout_from_another_profile(rt: &mut Runtime<State>) {
    let preflight = Gate::next(GET);
    let from = preflight.from;
    install(rt, false);
    preflight.entered(rt);
    switch(rt, false, false);
    wait(rt, |s| !busy(s));
    preflight.complete(true);
    for choice in ["cancel-logout", "discard-logout"] {
        rt.frame(0.);
        rt.click("account");
        rt.frame(0.);
        rt.click("option-0");
        rt.frame(0.);
        rt.update(|s, _| {
            assert!(s.core.has_pending_addon_edits() && !s.core.addons_unsaved());
            assert!(s.core.read().ctx.profile.auth.is_some());
        });
        rt.click(choice);
    }
    wait(rt, |s| {
        s.core.read().ctx.profile.auth.is_none() && !s.account.waiting
    });
    rt.update(|s, _| assert!(!s.core.has_pending_addon_edits()));
    assert!(calls(from, SET).is_empty());
}

pub(super) fn exercise(rt: &mut Runtime<State>) {
    reset(rt);
    opposite_edits(rt);
    two_edits(rt, false);
    two_edits(rt, true);
    leave_during_edit(rt, GET, false);
    leave_during_edit(rt, SET, false);
    leave_during_edit(rt, SET, true);
    failed_refresh(rt);
    upgrade(rt);
    ordered::exercise(rt);
    already_upgraded(rt);
    protection_changed(rt);
    return_to_admin(rt, Reply::Success);
    return_to_admin(rt, Reply::Lost);
    for all in [false, true] {
        switch_without_drafts(rt, all, false);
        switch_without_drafts(rt, all, true);
        for timing in [
            Timing::BeforeSwitch,
            Timing::DuringRead,
            Timing::AfterRead { success: true },
            Timing::AfterRead { success: false },
            Timing::LostBeforeSwitch,
            Timing::LostAfterRead,
        ] {
            remove_from_secondary(rt, all, timing);
        }
    }
    logout_from_another_profile(rt);
}
