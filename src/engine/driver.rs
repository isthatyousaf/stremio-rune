//! Keep Core's model updates and the collection coordinator on the same
//! thread. Core's stock Runtime publishes an untagged AddonsPushedToAPI event.
//! Once two profiles have sent identical lists, it is too late to tell which
//! one completed. Carry the originating session and operation with the future.
use std::{
    cell::{Ref, RefCell},
    collections::VecDeque,
    sync::{Arc, OnceLock, mpsc},
};

use stremio_core::constants::PROFILE_STORAGE_KEY;
use stremio_core::models::player::Selected;
use stremio_core::runtime::{
    Effect, EffectFuture, Env, Model, RuntimeEvent,
    msg::{Action, ActionLoad, Event, Internal, Msg},
};

use super::{
    Desktop, Field, Models, Update,
    addon_sync::{Collection, Command, ProfileReload, Stamp},
    progress::{self, Progress},
    storage::store,
};

struct Reply {
    stamp: Stamp,
    message: Box<Msg>,
}

#[derive(Clone)]
struct Inbox {
    tx: mpsc::Sender<Reply>,
    wake: Arc<OnceLock<rune::Waker>>,
}

impl Inbox {
    fn schedule(&self, stamp: Stamp, future: EffectFuture) {
        let inbox = self.clone();
        let resolve = move |future: stremio_core::runtime::EnvFuture<'static, Msg>| async move {
            let message = Box::new(future.await);
            if inbox.tx.send(Reply { stamp, message }).is_ok()
                && let Some(wake) = inbox.wake.get()
            {
                wake();
            }
        };
        match future {
            EffectFuture::Concurrent(future) => Desktop::exec_concurrent(resolve(future)),
            EffectFuture::Sequential(future) => Desktop::exec_sequential(resolve(future)),
        }
    }
}

pub(super) struct Driver {
    state: RefCell<State>,
    replies: mpsc::Receiver<Reply>,
    #[cfg(test)]
    pub(super) library_replies: std::cell::Cell<usize>,
}

struct State {
    model: Models,
    addons: Collection,
    progress: Progress,
    updates: VecDeque<Update>,
    inbox: Inbox,
}

impl Driver {
    pub fn new(model: Models, effects: impl IntoIterator<Item = Effect>) -> Self {
        let (tx, replies) = mpsc::channel();
        let mut state = State {
            addons: Collection::new(&model.ctx.profile),
            model,
            progress: Progress::default(),
            updates: VecDeque::new(),
            inbox: Inbox {
                tx,
                wake: Arc::default(),
            },
        };
        state.effects(state.addons.stamp(), effects);
        Self {
            state: RefCell::new(state),
            replies,
            #[cfg(test)]
            library_replies: std::cell::Cell::default(),
        }
    }

    pub fn listen(&self, wake: rune::Waker) {
        let inbox = self.state.borrow().inbox.clone();
        let _ = inbox.wake.set(wake.clone());
        wake();
    }

    pub fn read(&self) -> Ref<'_, Models> {
        Ref::map(self.state.borrow(), |s| &s.model)
    }

    pub fn addons(&self) -> Ref<'_, Collection> {
        Ref::map(self.state.borrow(), |s| &s.addons)
    }

    pub fn send(&self, field: Field, action: Action) {
        self.dispatch(|state| state.apply(state.addons.stamp(), Command::action(field, action)));
    }

    pub fn load_player(&self, selected: Selected, start_ms: u64) {
        self.dispatch(|state| {
            let load = Action::Load(ActionLoad::Player(Box::new(selected)));
            state.apply(state.addons.stamp(), Command::action(Field::Player, load));
            // Use the offset given to the decoder. A library reply may
            // change the saved position before the first frame is ready.
            state.progress = Progress::starting_at(&state.model, start_ms);
        });
    }

    pub fn discard_addon_changes(&self) {
        self.dispatch(|state| {
            if let Some((stamp, command)) = state.addons.discard(&state.model.ctx.profile) {
                state.update(stamp, command);
            }
        });
    }

    fn dispatch(&self, apply: impl FnOnce(&mut State)) {
        let mut state = self.state.borrow_mut();
        let idle = state.updates.is_empty();
        apply(&mut state);
        state.advance();
        if idle
            && !state.updates.is_empty()
            && let Some(wake) = state.inbox.wake.get().cloned()
        {
            drop(state);
            wake();
        }
    }

    pub fn next(&self) -> Option<Update> {
        let mut state = self.state.borrow_mut();
        loop {
            if let Some(update) = state.updates.pop_front() {
                return Some(update);
            }
            let Reply { stamp, message } = self.replies.try_recv().ok()?;
            // Let the delayed-reply test wait for actual delivery, even when
            // Core must never see the message.
            #[cfg(test)]
            if matches!(
                *message,
                Msg::Internal(stremio_core::runtime::msg::Internal::LibraryPullResult(..))
            ) {
                self.library_replies.set(self.library_replies.get() + 1);
            }
            state.reply(stamp, message);
        }
    }
}

impl State {
    fn reply(&mut self, stamp: Stamp, message: Box<Msg>) {
        if self.addons.accept(stamp, &message) {
            self.apply(stamp, Command::internal(message));
        } else if let Some((stamp, command)) =
            self.addons
                .finish_previous(stamp, &message, &store().drafts)
        {
            self.update(stamp, command);
        }
        self.advance();
    }

    fn advance(&mut self) {
        // Drain only after all synchronous effects of the previous message.
        // In particular ProfileChanged must reach storage before another edit.
        while let Some((stamp, command)) =
            self.addons.next(&self.model.ctx.profile, &store().drafts)
        {
            if let Msg::Event(event) = *command.message {
                self.updates.push_back(RuntimeEvent::CoreEvent(event));
            } else {
                self.update(stamp, command);
            }
        }
        if std::mem::take(&mut self.addons.persist_queue) {
            self.save_profile(self.addons.stamp());
        }
        if !self.addons.busy()
            && let Some(reload) = self.addons.reload.take()
            && !self.model.profiles.profiles.is_empty()
            && self
                .model
                .ctx
                .profile
                .auth
                .as_ref()
                .is_some_and(|auth| auth.user.is_master_account())
        {
            let manager = &mut self.model.profiles;
            if matches!(reload, ProfileReload::Missing)
                && !manager
                    .profiles
                    .iter()
                    .any(|p| !p.locked && p.is_master == Some(false) && p.addons.is_none())
            {
                return;
            }
            if matches!(reload, ProfileReload::All) {
                for profile in &mut manager.profiles {
                    profile.addons = None;
                    profile.content_settings = None;
                }
            }
            let load = ActionLoad::ProfilesManager(manager.selected.clone());
            self.update(
                self.addons.stamp(),
                Command::action(Field::Profiles, Action::Load(load)),
            );
        }
    }

    fn apply(&mut self, stamp: Stamp, command: Command) {
        if let Msg::Event(event) = *command.message {
            if self
                .addons
                .finish(stamp, &event, &self.model.ctx.profile, &store().drafts)
            {
                self.save_profile(stamp);
            }
            self.updates.push_back(RuntimeEvent::CoreEvent(event));
        } else if let Some((stamp, command)) =
            self.addons
                .prepare(stamp, command, &self.model.ctx.profile, &store().drafts)
        {
            self.update(stamp, command);
        }
    }

    fn save_profile(&self, stamp: Stamp) {
        let profile = &self.model.ctx.profile;
        let save = Desktop::set_storage(PROFILE_STORAGE_KEY, Some(profile));
        let uid = profile.uid();
        self.inbox.schedule(
            stamp,
            EffectFuture::Sequential(Box::pin(async move {
                let saved = Event::ProfilePushedToStorage { uid };
                Msg::Event(match save.await {
                    Ok(()) => saved,
                    Err(error) => Event::Error {
                        error: error.into(),
                        source: Box::new(saved),
                    },
                })
            })),
        );
    }

    fn update(&mut self, stamp: Stamp, mut command: Command) {
        let checkpoint = match command.field {
            Some(Field::Player) => self
                .progress
                .before_player(&mut self.model, &mut command.message),
            // Core rewrites recent items even if another title changed.
            None => matches!(
                *command.message,
                Msg::Internal(Internal::LibraryChanged(true))
            ),
            _ => false,
        };
        let (mut effects, fields) = match command.field {
            Some(Field::Player) if matches!(*command.message, Msg::Action(Action::Unload)) => {
                self.progress.unload(&mut self.model, &command.message)
            }
            Some(field) => self.model.update_field(&command.message, &field),
            None => progress::update_all(&mut self.model, &command.message),
        };
        let stamp = self.addons.after_update(
            stamp,
            &command.message,
            &mut effects,
            &self.model.ctx.profile,
            &store().drafts,
        );
        if !fields.is_empty() {
            self.updates.push_back(RuntimeEvent::NewState(fields));
        }
        self.effects(stamp, effects);
        if checkpoint && let Some(save) = progress::checkpoint(&self.model) {
            self.inbox.schedule(stamp, save);
        }
    }

    fn effects(&mut self, stamp: Stamp, effects: impl IntoIterator<Item = Effect>) {
        for effect in effects {
            match effect {
                Effect::Msg(msg) => self.apply(stamp, Command::internal(msg)),
                Effect::Future(future) => self.inbox.schedule(stamp, future),
            }
        }
    }
}
