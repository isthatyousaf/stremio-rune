//! Recovery is scoped to one profile and one add-on URL. A confirmed click
//! is saved even while its initial read is pending. Only a matching upload
//! can clear a submitted edit. Recovery never automatically sends an edit.
use std::{collections::BTreeMap, sync::Mutex};

use serde::{Deserialize, Serialize};
use stremio_core::{
    models::ctx::CtxError,
    runtime::msg::{Action, ActionCtx, Event, Internal, Msg},
    types::{
        addon::Descriptor,
        profile::{Profile, UserId},
    },
};
use url::Url;

use super::addon_sync::Stamp;

#[derive(Clone, Copy)]
enum Kind {
    Install,
    Upgrade,
    Uninstall,
}

#[derive(Clone, Copy)]
pub(super) struct Change<'a> {
    addon: &'a Descriptor,
    kind: Kind,
    pub all: bool,
}

impl<'a> Change<'a> {
    pub fn from_message(msg: &'a Msg) -> Option<Self> {
        let (addon, kind, all) = match msg {
            Msg::Internal(Internal::InstallAddon {
                addon,
                update_all_profiles,
            }) => (addon, Kind::Install, *update_all_profiles),
            Msg::Internal(Internal::UninstallAddon {
                addon,
                update_all_profiles,
            }) => (addon, Kind::Uninstall, *update_all_profiles),
            Msg::Action(Action::Ctx(ActionCtx::UpgradeAddon(addon))) => {
                (addon, Kind::Upgrade, false)
            }
            _ => return None,
        };
        Some(Self { addon, kind, all })
    }

    pub fn url(&self) -> &Url {
        &self.addon.transport_url
    }

    pub fn rejected(self) -> Event {
        let id = self.addon.manifest.id.clone();
        let transport_url = self.url().clone();
        let source = match self.kind {
            Kind::Install => Event::AddonInstalled { transport_url, id },
            Kind::Uninstall => Event::AddonUninstalled { transport_url, id },
            Kind::Upgrade => Event::AddonUpgraded { transport_url, id },
        };
        Event::Error {
            error: stremio_core::runtime::EnvError::Fetch(
                "This addon changed. Check the current list before editing it.".to_owned(),
            )
            .into(),
            source: Box::new(source),
        }
    }
}

// An administrator's last confirmed intent can outlive the process.
// The request tag is only meaningful to the process that sent the change.
#[derive(Clone, Deserialize, Serialize)]
struct SharedChange {
    installed: bool,
    #[serde(skip)]
    request: Option<Stamp>,
    // An explicit rejection of a later retry does not explain whether
    // the preceding, unanswered administrator request reached the server.
    #[serde(skip)]
    previous_intent: Option<bool>,
}

#[derive(Clone, Deserialize, Serialize)]
struct Edit {
    url: Url,
    desired: Option<Descriptor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    previous: Option<Descriptor>,
    // In this process Core still has a command for this edit. After a
    // restart there is no command, so it becomes a normal recovery entry.
    #[serde(skip)]
    queued: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    shared: Option<SharedChange>,
}

impl Edit {
    fn new(profile: &Profile, change: Change<'_>) -> Option<Self> {
        let previous = match change.kind {
            Kind::Install => None,
            Kind::Uninstall => Some(change.addon.clone()),
            Kind::Upgrade => Some(
                profile
                    .addons
                    .iter()
                    .find(|a| a.transport_url == *change.url())?
                    .clone(),
            ),
        };
        Some(Self {
            url: change.url().clone(),
            desired: (!matches!(change.kind, Kind::Uninstall)).then(|| change.addon.clone()),
            previous,
            queued: true,
            shared: None,
        })
    }

    // While the upgrade's initial read is pending, both clicks see the
    // old manifest. The removal follows the exact upgrade the user chose,
    // never an arbitrary new copy fetched from the server.
    fn follow_upgrade(&mut self, earlier: &[Self]) {
        if self.desired.is_none()
            && self.previous.is_some()
            && let Some(last) = earlier.iter().rev().find(|e| e.url == self.url)
            && last.desired.is_some()
            && last.applicable(self.previous.as_ref())
        {
            self.previous.clone_from(&last.desired);
        }
    }

    // A refresh may have installed, upgraded or protected this URL since
    // the user reviewed its manifest. Never replace an unexpected descriptor.
    fn applicable(&self, current: Option<&Descriptor>) -> bool {
        if current.is_some_and(|a| a.flags.protected)
            || self.desired.as_ref().is_some_and(|a| {
                a.transport_url != self.url || a.manifest.behavior_hints.configuration_required
            })
        {
            return false;
        }
        match (&self.previous, current) {
            (None, None) => self.desired.is_some(),
            (Some(before), Some(now)) if before == now => {
                self.desired.as_ref().is_none_or(|next| {
                    next.manifest.id == now.manifest.id
                        && next.manifest.version >= now.manifest.version
                        && next.flags == now.flags
                        && next != now
                })
            }
            _ => false,
        }
    }
}

#[derive(Default, Deserialize, Serialize)]
pub(super) struct Drafts(BTreeMap<String, Vec<Edit>>);

impl Drafts {
    fn interrupt(&mut self) {
        // Keep the full sequence. A removal can depend on an upgrade
        // whose reply never arrived.
        for edit in self.0.values_mut().flatten() {
            edit.queued = false;
        }
    }
}

#[derive(Default, Deserialize)]
pub(super) struct SavedProfile {
    #[serde(flatten)]
    pub profile: Profile,
    #[serde(default, rename = "runePendingAddons")]
    pub pending: Drafts,
}

#[derive(Default)]
pub(super) struct Journal(Mutex<Drafts>);

impl Journal {
    pub fn restore(&self, mut drafts: Drafts) {
        drafts.interrupt();
        for edits in drafts.0.values_mut() {
            for index in 1..edits.len() {
                let (earlier, rest) = edits.split_at_mut(index);
                rest[0].follow_upgrade(earlier);
            }
        }
        *self.0.lock().expect("add-on drafts") = drafts;
    }

    pub fn interrupt(&self) {
        self.0.lock().expect("add-on drafts").interrupt();
    }

    pub fn encode(&self, profile: &impl Serialize) -> serde_json::Result<Vec<u8>> {
        #[derive(Serialize)]
        struct Saved<'a, T> {
            #[serde(flatten)]
            profile: &'a T,
            #[serde(rename = "runePendingAddons")]
            drafts: &'a Drafts,
        }
        let drafts = self.0.lock().expect("add-on drafts");
        if drafts.0.is_empty() {
            serde_json::to_vec(profile)
        } else {
            serde_json::to_vec(&Saved {
                profile,
                drafts: &drafts,
            })
        }
    }

    pub fn queue(&self, profile: &Profile, change: Change<'_>) -> bool {
        let (Some(uid), Some(mut edit)) = (profile.uid(), Edit::new(profile, change)) else {
            return false;
        };
        let mut drafts = self.0.lock().expect("add-on drafts");
        let edits = drafts.0.entry(uid.0).or_default();
        edit.follow_upgrade(edits);
        edits.push(edit);
        true
    }

    pub fn valid(&self, profile: &Profile, change: Change<'_>) -> bool {
        let Some(uid) = profile.uid() else {
            return false;
        };
        let drafts = self.0.lock().expect("add-on drafts");
        let Some(next) = drafts
            .0
            .get(&uid.0)
            .and_then(|edits| edits.iter().find(|e| e.queued && e.url == *change.url()))
        else {
            return false;
        };
        let current = profile.addons.iter().find(|a| a.transport_url == next.url);
        next.applicable(current)
            || (change.all
                && matches!(change.kind, Kind::Install)
                && current.is_some_and(|a| !a.flags.protected && Some(a) == next.desired.as_ref()))
    }

    fn update(&self, profile: &Profile, apply: impl FnOnce(&mut Vec<Edit>) -> bool) -> bool {
        let Some(uid) = profile.uid() else {
            return false;
        };
        let mut drafts = self.0.lock().expect("add-on drafts");
        let edits = drafts.0.entry(uid.0.clone()).or_default();
        let changed = apply(edits);
        if edits.is_empty() {
            drafts.0.remove(&uid.0);
        }
        changed
    }

    // Called in command order. A later click on the same URL is still queued.
    pub fn submit(&self, profile: &Profile, url: &Url, accepted: bool) -> bool {
        self.update(profile, |edits| {
            let Some(pos) = edits.iter().position(|e| e.queued && e.url == *url) else {
                return false;
            };
            if accepted {
                edits[pos].queued = false;
            } else {
                edits.remove(pos);
            }
            true
        })
    }

    pub fn has_edits(&self) -> bool {
        !self.0.lock().expect("add-on drafts").0.is_empty()
    }

    fn any_edit(&self, profile: &Profile, matches: impl Fn(&Edit) -> bool) -> bool {
        let Some(uid) = profile.uid() else {
            return false;
        };
        let drafts = self.0.lock().expect("add-on drafts");
        drafts
            .0
            .get(&uid.0)
            .is_some_and(|edits| edits.iter().any(matches))
    }

    pub fn pending(&self, profile: &Profile) -> bool {
        self.any_edit(profile, |e| !e.queued)
    }

    pub fn acknowledge_list(&self, profile: &Profile) -> bool {
        self.update(profile, |edits| {
            let before = edits.len();
            edits.retain(|e| e.queued);
            before != edits.len()
        })
    }

    // Single-URL requests affect either one managed profile or all profiles.
    // Only older submitted edits are superseded, never a click still queued.
    pub fn track_shared(
        &self,
        stamp: Stamp,
        url: &Url,
        target: Option<&UserId>,
        installed: bool,
    ) -> bool {
        let mut changed = false;
        let mut drafts = self.0.lock().expect("add-on drafts");
        for (id, edits) in &mut drafts.0 {
            if target.is_none_or(|user| user.0 == *id) {
                for edit in edits.iter_mut().filter(|e| !e.queued && e.url == *url) {
                    edit.shared = Some(SharedChange {
                        installed,
                        request: Some(stamp),
                        previous_intent: edit.shared.as_ref().map(|s| s.installed),
                    });
                    changed = true;
                }
            }
        }
        changed
    }

    #[cfg(test)]
    pub fn awaiting_shared(&self, profile: &Profile) -> bool {
        self.any_edit(profile, |e| {
            e.shared.as_ref().is_some_and(|s| s.request.is_some())
        })
    }

    pub fn finish_shared(&self, stamp: Stamp, response: &Event) -> bool {
        let mut matched = false;
        self.0.lock().expect("add-on drafts").0.retain(|_, edits| {
            edits.retain_mut(|edit| {
                let Some(shared) = edit.shared.as_mut().filter(|s| s.request == Some(stamp)) else {
                    return true;
                };
                matched = true;
                shared.request = None;
                match response {
                    Event::AddonsPushedToAPI { .. } => return false,
                    Event::Error {
                        error: CtxError::Env(_),
                        ..
                    } => {
                        // No valid API response. Reconcile the intent with
                        // the next read exactly as after an interrupted save.
                        shared.previous_intent = None;
                    }
                    _ => {
                        if let Some(previous) = shared.previous_intent.take() {
                            shared.installed = previous;
                        } else {
                            edit.shared = None;
                        }
                    }
                }
                true
            });
            !edits.is_empty()
        });
        matched
    }

    pub fn clear(&self, profile: &Profile) -> bool {
        profile.uid().is_some_and(|id| {
            self.0
                .lock()
                .expect("add-on drafts")
                .0
                .remove(&id.0)
                .is_some()
        })
    }

    pub fn merge(&self, profile: &Profile, remote: &mut Vec<Descriptor>) -> bool {
        self.update(profile, |edits| {
            let count = edits.len();
            let mut migrated = false;
            let original = (count > 1).then(|| remote.clone());
            edits.retain_mut(|change| {
                if change.queued {
                    return true;
                }
                let at = remote.iter().position(|a| a.transport_url == change.url);
                let current = at.map(|i| &remote[i]);
                // We have no reliable acknowledgement. If the server
                // matches the later admin change, do not replay a contrary
                // local edit. No shared request is ever sent on recovery.
                if let Some(shared) = change.shared.take() {
                    migrated = true;
                    // Earlier edits may have already changed the working
                    // list. Only the unmodified response is evidence.
                    let installed = original.as_ref().map_or(current.is_some(), |addons| {
                        addons.iter().any(|a| a.transport_url == change.url)
                    });
                    if shared.installed == installed {
                        return false;
                    }
                }
                // Earlier builds only recorded a URL for removals. Use the
                // first observed copy as the baseline for explicit Resolve.
                if change.desired.is_none() && change.previous.is_none() {
                    change.previous = current.cloned();
                    migrated = true;
                }
                if !change.applicable(current) {
                    return false;
                }
                match (at, &change.desired) {
                    (Some(i), None) => {
                        remote.remove(i);
                    }
                    (Some(i), Some(addon)) => remote[i] = addon.clone(),
                    (None, Some(addon)) => remote.push(addon.clone()),
                    (None, None) => return false,
                }
                true
            });
            // Opposite edits may have cancelled out. Do not offer an
            // unnecessary replacement of the entire server collection.
            if original.as_ref() == Some(remote) {
                edits.retain(|e| e.queued);
            }
            migrated || count != edits.len()
        })
    }
}
