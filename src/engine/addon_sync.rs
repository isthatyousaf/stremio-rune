//! A collection belongs to a login and profile, including a new PIN unlock of
//! the same profile. Only a successful read in this session makes it editable.
//! Guard the mutations Core actually performs, including Trakt's internal ones.
use std::collections::VecDeque;

use stremio_core::{
    runtime::{
        Effect,
        msg::{Action, ActionCtx, ActionProfilesManager, Event, Internal, Msg},
    },
    types::{
        api::APIRequest,
        profile::{Profile, UserId},
    },
};

use super::{
    Field,
    drafts::{Change, Journal},
};

pub(super) struct Command {
    pub field: Option<Field>,
    pub message: Box<Msg>,
    queued: bool,
}

impl Command {
    pub fn action(field: Field, action: Action) -> Self {
        Self {
            field: Some(field),
            message: Box::new(Msg::Action(action)),
            queued: false,
        }
    }

    pub fn internal(message: Box<Msg>) -> Self {
        Self {
            field: None,
            message,
            queued: false,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Request {
    Read,
    Rebase,
    Discard,
    Edit,
    Save,
    AllProfiles,
    OtherProfile {
        target: UserId,
        url: url::Url,
        install: bool,
    },
    Import,
}

impl Request {
    fn for_message(msg: &Msg) -> Option<Self> {
        match msg {
            Msg::Action(Action::Ctx(ActionCtx::PullAddonsFromAPI)) => Some(Self::Read),
            Msg::Action(Action::Ctx(ActionCtx::PushAddonsToAPI)) => Some(Self::Save),
            Msg::Action(Action::ProfilesManager(
                action @ (ActionProfilesManager::InstallAddonForProfile { profile_id, addon }
                | ActionProfilesManager::UninstallAddonForProfile { profile_id, addon }),
            )) => Some(Self::OtherProfile {
                target: profile_id.clone(),
                url: addon.transport_url.clone(),
                install: matches!(action, ActionProfilesManager::InstallAddonForProfile { .. }),
            }),
            Msg::Action(Action::ProfilesManager(ActionProfilesManager::ImportAccount {
                ..
            })) => Some(Self::Import),
            _ => Change::from_message(msg)
                .map(|c| if c.all { Self::AllProfiles } else { Self::Edit }),
        }
    }
}

// An old response must not complete a newer operation, even if the profile,
// auth key and returned URL list are all identical.
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Stamp {
    session: u64,
    operation: u64,
    profiles: u64,
}

#[derive(Clone, Copy)]
pub(super) enum ProfileReload {
    Missing,
    All,
}

// Core starts a read on every switch. Keep an outstanding administrator
// write across switches even when no local drafts exist. Wait for both
// responses, then read again before allowing another edit.
#[derive(Default, Clone, Copy)]
enum SwitchRead {
    #[default]
    Normal,
    Overlapping(Stamp),
    AwaitingWrite(Stamp),
    AwaitingRead,
}

#[derive(Default)]
pub(super) struct Collection {
    switch_read: SwitchRead,
    current: Stamp,
    active: Option<Request>,
    waiting: VecDeque<(Request, Command)>,
    fresh: bool,
    persist_read: bool,
    pub persist_queue: bool,
    pub reload: Option<ProfileReload>,
    pub loading: bool,
    pub unsaved: bool,
}

impl Collection {
    pub fn new(profile: &Profile) -> Self {
        // The cached list may be incomplete if the last process exited
        // mid-switch. State::new requests a fresh copy before opening links.
        Self {
            loading: profile.auth.is_some(),
            ..Self::default()
        }
    }

    pub fn stamp(&self) -> Stamp {
        Stamp {
            operation: 0,
            ..self.current
        }
    }

    pub fn busy(&self) -> bool {
        self.active.is_some() || self.loading
    }

    #[cfg(test)]
    pub fn waiting_for_shared_write(&self) -> bool {
        matches!(self.switch_read, SwitchRead::AwaitingWrite(_))
    }

    #[cfg(test)]
    pub fn waiting_for_initial_read(&self) -> bool {
        matches!(self.switch_read, SwitchRead::AwaitingRead)
    }

    fn outstanding_admin(&self) -> Option<Stamp> {
        match self.switch_read {
            SwitchRead::Overlapping(write) | SwitchRead::AwaitingWrite(write) => Some(write),
            _ if matches!(
                self.active,
                Some(Request::AllProfiles | Request::OtherProfile { .. })
            ) =>
            {
                Some(self.current)
            }
            _ => None,
        }
    }

    pub fn can_resolve(&self) -> bool {
        self.unsaved && !self.busy()
    }

    fn begin(&mut self, request: Request) -> Stamp {
        self.current.operation += 1;
        self.active = Some(request);
        self.current
    }

    pub fn accept(&self, stamp: Stamp, msg: &Msg) -> bool {
        if stamp.session != self.current.session {
            return false;
        }
        // Filter before the model sees a response. Core otherwise overwrites
        // the profile and schedules a save before emitting the public event.
        match msg {
            Msg::Internal(Internal::AddonsAPIResult(..)) => {
                self.current == stamp
                    && matches!(
                        self.active,
                        Some(Request::Read | Request::Discard | Request::Rebase)
                    )
            }
            Msg::Internal(Internal::ImportAccountResult(_)) => {
                self.current == stamp && self.active == Some(Request::Import)
            }
            Msg::Event(event) if is_upload(event) => self.current == stamp,
            _ => true,
        }
    }

    // A previous profile's response never enters Core. It may settle the
    // matching administrator write and release a waiting read.
    pub fn finish_previous(
        &mut self,
        stamp: Stamp,
        msg: &Msg,
        drafts: &Journal,
    ) -> Option<(Stamp, Command)> {
        let Msg::Event(event) = msg else { return None };
        if stamp.session == self.current.session
            || self.outstanding_admin() != Some(stamp)
            || !is_upload(event)
        {
            return None;
        }
        self.persist_queue |= drafts.finish_shared(stamp, event);
        if matches!(self.switch_read, SwitchRead::AwaitingWrite(_)) {
            return Some(self.refresh_after_admin());
        }
        self.switch_read = SwitchRead::AwaitingRead;
        None
    }

    fn refresh_after_admin(&mut self) -> (Stamp, Command) {
        self.switch_read = SwitchRead::Normal;
        self.current.profiles += 1;
        self.reload = Some(ProfileReload::All);
        self.refresh(Request::Read)
    }

    pub fn discard(&mut self, profile: &Profile) -> Option<(Stamp, Command)> {
        if !self.can_resolve() || profile.auth.is_none() || profile.addons_locked {
            return None;
        }
        self.loading = true;
        Some(self.refresh(Request::Discard))
    }

    pub fn prepare(
        &mut self,
        stamp: Stamp,
        mut command: Command,
        profile: &Profile,
        drafts: &Journal,
    ) -> Option<(Stamp, Command)> {
        if matches!(
            *command.message,
            Msg::Internal(Internal::AddonsAPIResult(..))
        ) {
            match self.switch_read {
                SwitchRead::Overlapping(write) => {
                    self.switch_read = SwitchRead::AwaitingWrite(write);
                    return None;
                }
                SwitchRead::AwaitingRead => return Some(self.refresh_after_admin()),
                _ => {}
            }
        }
        // Profile management fetches a separate snapshot for all profiles.
        // Never let a snapshot requested before an edit replace its result.
        if matches!(
            *command.message,
            Msg::Internal(Internal::ProfilesAddonsResult(..))
        ) && (stamp.profiles != self.current.profiles
            || !matches!(self.switch_read, SwitchRead::Normal)
            || matches!(
                self.active,
                Some(Request::OtherProfile { .. } | Request::AllProfiles | Request::Import)
            ))
        {
            self.reload.get_or_insert(ProfileReload::Missing);
            return None;
        }
        if let Msg::Internal(Internal::AddonsAPIResult(
            APIRequest::AddonCollectionGet { auth_key, .. },
            Ok(remote),
        )) = &mut *command.message
            && profile.auth_key() == Some(auth_key)
        {
            // The list may equal the cache even as a pending change becomes
            // confirmed. Persist that confirmation independently of Core.
            self.persist_read = if self.active == Some(Request::Discard) || !can_manage(profile) {
                drafts.clear(profile)
            } else {
                drafts.merge(profile, remote)
            };
        }
        let Some(request) = Request::for_message(&command.message) else {
            return Some((stamp, command));
        };
        if profile.auth.is_none() {
            return Some((stamp, command));
        }
        if let Some(change) = Change::from_message(&command.message) {
            if profile.addons_locked || !can_manage(profile) {
                return None;
            }
            // Only edits confirmed against a loaded profile can outlive a
            // switch. Internal work during the initial load waits in memory.
            if !self.loading {
                command.queued = drafts.queue(profile, change);
                self.persist_queue |= command.queued;
            }
        }
        if self.active.is_some() {
            // Refreshes are redundant. Never defer a full-list replacement.
            if !matches!(request, Request::Read | Request::Save) {
                self.waiting.push_back((request, command));
            }
            return None;
        }
        if request == Request::Read {
            if self.unsaved && !profile.addons_locked {
                return None;
            }
            self.loading |= profile.addons_locked;
            return Some((self.begin(request), command));
        }
        if request == Request::Save {
            if self.loading || profile.addons_locked || !can_manage(profile) {
                return None;
            }
            if drafts.pending(profile) {
                self.loading = true;
                return Some(self.refresh(Request::Rebase));
            }
            return Some((self.begin(request), command));
        }
        self.waiting.push_back((request, command));
        None
    }

    fn refresh(&mut self, purpose: Request) -> (Stamp, Command) {
        (
            self.begin(purpose),
            Command::action(Field::Ctx, Action::Ctx(ActionCtx::PullAddonsFromAPI)),
        )
    }

    pub fn after_update(
        &mut self,
        stamp: Stamp,
        msg: &Msg,
        effects: &mut Vec<Effect>,
        profile: &Profile,
        drafts: &Journal,
    ) -> Stamp {
        match msg {
            Msg::Internal(Internal::CtxAuthResult(_, Ok(_))) if effects.iter().any(
                |e| matches!(e, Effect::Msg(m) if matches!(**m, Msg::Event(Event::UserAuthenticated { .. })))
            ) => {
                drafts.restore(Default::default());
                self.reset()
            }
            Msg::Internal(Internal::ProfileChanged) => {
                // Core captured both the profile and queued changes in this save.
                self.persist_queue = false;
                stamp
            }
            Msg::Internal(Internal::Logout(_)) => {
                drafts.restore(Default::default());
                self.reset()
            }
            Msg::Internal(Internal::ProfileSwitched { .. }) => {
                drafts.interrupt();
                let pending = self.outstanding_admin();
                self.reset();
                if let Some(write) = pending {
                    self.switch_read = SwitchRead::Overlapping(write);
                }
                self.loading = true;
                // Core starts its own collection fetch only if the profile
                // changed. An unchanged, empty profile still needs a read.
                if !effects.iter().any(|e| matches!(e, Effect::Msg(m) if matches!(**m, Msg::Internal(Internal::ProfileChanged)))) {
                    effects.push(Effect::Msg(Box::new(Msg::Action(Action::Ctx(ActionCtx::PullAddonsFromAPI)))));
                    return self.stamp();
                }
                self.begin(Request::Read)
            }
            Msg::Internal(Internal::ImportAccountResult(Ok(response)))
                if profile.uid().as_ref() == Some(&response.profile_id) => {
                self.current.profiles += 1;
                // ActiveProfileDataImported issues its own GET synchronously.
                // Transition before AccountImported releases the import slot.
                self.loading = true;
                self.begin(Request::Read)
            }
            _ => stamp,
        }
    }

    fn reset(&mut self) -> Stamp {
        let session = self.current.session + 1;
        *self = Self::default();
        self.current.session = session;
        self.stamp()
    }

    // Return true when a keyring-only change needs a new profile save.
    pub fn finish(
        &mut self,
        stamp: Stamp,
        event: &Event,
        profile: &Profile,
        drafts: &Journal,
    ) -> bool {
        if stamp != self.current {
            return false;
        }
        let (source, failed) = match event {
            Event::Error { source, .. } => (source.as_ref(), true),
            _ => (event, false),
        };
        let mut persist = false;
        match (self.active.as_ref(), source) {
            (
                Some(Request::Read | Request::Discard | Request::Rebase),
                Event::AddonsPulledFromAPI { .. },
            ) => {
                self.loading = false;
                if !failed {
                    self.fresh = true;
                    self.unsaved = drafts.pending(profile);
                    if self.active == Some(Request::Rebase) && self.unsaved {
                        self.waiting.push_front((
                            Request::Save,
                            Command::action(Field::Ctx, Action::Ctx(ActionCtx::PushAddonsToAPI)),
                        ));
                    }
                    persist = std::mem::take(&mut self.persist_read);
                } else {
                    drafts.interrupt();
                    self.unsaved |= drafts.pending(profile);
                }
            }
            (
                Some(Request::Edit | Request::AllProfiles),
                Event::AddonInstalled { transport_url, .. }
                | Event::AddonUninstalled { transport_url, .. }
                | Event::AddonUpgraded { transport_url, .. },
            ) => {
                // Core emits this before ProfileChanged. Keep later, queued
                // edits separate until their own commands reach Core.
                persist = drafts.submit(profile, transport_url, !failed);
                if !failed {
                    if self.active == Some(Request::AllProfiles) {
                        drafts.track_shared(
                            stamp,
                            transport_url,
                            None,
                            matches!(source, Event::AddonInstalled { .. }),
                        );
                    }
                    return false;
                }
            }
            (Some(Request::Edit | Request::Save), Event::AddonsPushedToAPI { .. }) => {
                self.unsaved = failed;
                if !failed {
                    persist = drafts.acknowledge_list(profile);
                }
            }
            (
                Some(Request::AllProfiles | Request::OtherProfile { .. }),
                Event::AddonsPushedToAPI { .. },
            ) => {
                self.current.profiles += 1;
                persist = drafts.finish_shared(stamp, event);
                // Core applies these changes optimistically in ProfilesManager.
                if failed || self.active == Some(Request::AllProfiles) {
                    self.reload = Some(ProfileReload::All);
                }
                if self.active == Some(Request::AllProfiles) {
                    self.unsaved = failed || drafts.pending(profile);
                }
            }
            (Some(Request::Import), Event::AccountImported { .. } | Event::AccountImportFailed) => {
                self.current.profiles += 1;
            }
            _ => return false,
        }
        self.active = None;
        persist
    }

    pub fn next(&mut self, profile: &Profile, drafts: &Journal) -> Option<(Stamp, Command)> {
        if self.active.is_some() {
            return None;
        }
        let fresh = std::mem::take(&mut self.fresh);
        loop {
            let (kind, mut command) = self.waiting.pop_front()?;
            let blocked =
                self.loading || profile.addons_locked || (self.unsaved && kind == Request::Import);
            if blocked && !matches!(kind, Request::OtherProfile { .. }) {
                // Never replay a write automatically after Retry. Confirmed
                // edits remain in the keyring. Release the import UI too.
                if kind == Request::Import {
                    let event = Event::Error {
                        error: stremio_core::runtime::EnvError::Fetch(
                            "Resolve the add-on sync problem before importing an account."
                                .to_owned(),
                        )
                        .into(),
                        source: Box::new(Event::AccountImportFailed),
                    };
                    return Some((self.stamp(), Command::internal(Box::new(Msg::Event(event)))));
                }
                continue;
            }
            if let Some(change) = Change::from_message(&command.message) {
                let url = change.url();
                if !command.queued {
                    command.queued = drafts.queue(profile, change);
                    self.persist_queue |= command.queued;
                }
                if kind == Request::Edit && self.unsaved {
                    // A previous upload failed after this click. Include both
                    // changes in Resolve without automatically uploading.
                    self.persist_queue |= drafts.submit(profile, url, true);
                    self.loading = true;
                    return Some(self.refresh(Request::Read));
                }
                if !can_manage(profile) || !drafts.valid(profile, change) {
                    self.persist_queue |= drafts.submit(profile, url, false);
                    let error = Msg::Event(change.rejected());
                    return Some((self.stamp(), Command::internal(Box::new(error))));
                }
            }
            if kind == Request::Edit && !fresh {
                // Stremio replaces the full collection for this operation.
                self.waiting.push_front((kind, command));
                return Some(self.refresh(Request::Read));
            }
            let stamp = self.begin(kind);
            if let Some(Request::OtherProfile {
                target,
                url,
                install,
            }) = &self.active
            {
                self.persist_queue |= drafts.track_shared(stamp, url, Some(target), *install);
            }
            return Some((stamp, command));
        }
    }
}

fn is_upload(event: &Event) -> bool {
    match event {
        Event::Error { source, .. } => matches!(**source, Event::AddonsPushedToAPI { .. }),
        _ => matches!(event, Event::AddonsPushedToAPI { .. }),
    }
}

fn can_manage(profile: &Profile) -> bool {
    crate::account::current(profile)
        .is_none_or(|p| p.can_manage_addons != Some(false) && p.locked != Some(true))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identical_uploads_in_different_sessions_and_operations_have_distinct_completions() {
        let mut sync = Collection::default();
        let profile = Profile::default();
        let drafts = Journal::default();
        let uploaded = || Event::AddonsPushedToAPI {
            transport_urls: vec![],
        };
        let previous_profile = sync.begin(Request::Edit);
        sync.reset();
        let previous_edit = sync.begin(Request::Edit);
        sync.finish(previous_edit, &uploaded(), &profile, &drafts);
        let pending = sync.begin(Request::Edit);
        for stale in [previous_profile, previous_edit] {
            assert!(!sync.accept(stale, &Msg::Event(uploaded())));
            assert!(!sync.finish(stale, &uploaded(), &profile, &drafts));
            assert!(sync.busy());
        }
        let error = Event::Error {
            error: stremio_core::runtime::EnvError::Fetch("offline".into()).into(),
            source: Box::new(uploaded()),
        };
        assert!(sync.accept(pending, &Msg::Event(error.clone())));
        sync.finish(pending, &error, &profile, &drafts);
        assert!(sync.can_resolve());
        sync.finish(previous_profile, &uploaded(), &profile, &drafts);
        assert!(sync.can_resolve());
    }

    #[test]
    fn pin_unlock_rejects_old_library_replies_even_with_the_same_account_key() {
        use stremio_core::types::{
            api::{DatastoreCommand, DatastoreRequest},
            profile::AuthKey,
        };
        let mut sync = Collection::default();
        let reply = Msg::Internal(Internal::LibraryPullResult(
            DatastoreRequest {
                auth_key: AuthKey("same-key".into()),
                collection: "libraryItem".into(),
                command: DatastoreCommand::Get {
                    ids: vec!["film".into()],
                    all: false,
                },
            },
            Ok(vec![]),
        ));
        let before_unlock = sync.stamp();
        assert!(sync.accept(before_unlock, &reply));
        sync.reset();
        let after_unlock = sync.stamp();
        assert!(!sync.accept(before_unlock, &reply));
        assert!(sync.accept(after_unlock, &reply));
    }

    #[test]
    fn locked_list_cancels_queued_edits_and_reports_blocked_import() {
        let mut sync = Collection::default();
        let profile = Profile {
            addons_locked: true,
            ..Profile::default()
        };
        let placeholder = || Command::action(Field::Ctx, Action::Ctx(ActionCtx::PullAddonsFromAPI));
        for _ in 0..2048 {
            sync.waiting.push_back((Request::Edit, placeholder()));
        }
        sync.waiting.push_back((Request::Import, placeholder()));
        let drafts = Journal::default();
        let (_, command) = sync.next(&profile, &drafts).unwrap();
        assert!(
            matches!(*command.message, Msg::Event(Event::Error {source,..}) if matches!(*source,Event::AccountImportFailed))
        );
        assert!(sync.next(&Profile::default(), &drafts).is_none());
        assert!(!sync.busy());
    }
}
