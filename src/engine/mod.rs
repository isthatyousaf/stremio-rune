mod addon_sync;
#[cfg(test)]
mod auth_test;
pub(crate) mod check;
mod drafts;
mod driver;
mod index;
mod model;
#[cfg(test)]
pub(crate) mod visual;
pub(crate) use index::Index;
mod platform;
mod progress;
pub(crate) mod server;
mod storage;

use anyhow::Result;
use std::cell::Ref;
use stremio_core::{
    models::{ctx::CtxError, player::Selected},
    runtime::{
        RuntimeEvent,
        msg::{Action, ActionCtx, ActionLoad},
    },
};

pub(crate) use model::{Models, ModelsField as Field};
pub(crate) use platform::{Desktop, GET, IO, bounded, signin_response};

pub(crate) type Update = RuntimeEvent<Desktop, Models>;

pub(crate) struct Engine {
    inner: driver::Driver,
}

impl Engine {
    pub(crate) fn start(ephemeral: bool) -> Result<Self> {
        storage::initialize(ephemeral)?;
        let (model, effects) = IO
            .block_on(Models::restore())
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        Ok(Self {
            inner: driver::Driver::new(model, effects),
        })
    }

    pub(crate) fn listen(&self, wake: rune::Waker) {
        self.inner.listen(wake);
    }

    pub(crate) fn read(&self) -> Ref<'_, Models> {
        self.inner.read()
    }

    pub(crate) fn next(&self) -> Option<Update> {
        self.inner.next()
    }

    pub(crate) fn send(&self, field: Field, action: Action) {
        self.inner.send(field, action);
    }

    pub(crate) fn addons_loading(&self) -> bool {
        self.inner.addons().loading
    }

    pub(crate) fn load(&self, field: Field, load: ActionLoad) {
        self.send(field, Action::Load(load));
    }

    pub(crate) fn load_player(&self, selected: Selected, start_ms: u64) {
        self.inner.load_player(selected, start_ms);
    }

    pub(crate) fn account(&self, action: ActionCtx) {
        self.send(Field::Ctx, Action::Ctx(action));
    }

    pub(crate) fn addons_unsaved(&self) -> bool {
        self.inner.addons().unsaved
    }

    pub(crate) fn has_pending_addon_edits(&self) -> bool {
        storage::store().drafts.has_edits()
    }

    pub(crate) fn can_resolve_addons(&self) -> bool {
        self.inner.addons().can_resolve()
    }

    pub(crate) fn discard_addon_changes(&self) {
        self.inner.discard_addon_changes();
    }

    pub(crate) fn sync(&self) {
        if self.read().ctx.profile.auth.is_some() {
            // Only an explicit decision in Addons may discard an unsaved edit.
            if !self.addons_unsaved() {
                self.account(ActionCtx::PullAddonsFromAPI);
            }
            self.account(ActionCtx::PullUserFromAPI { token: None });
            self.account(ActionCtx::SyncLibraryWithAPI);
        }
        self.account(ActionCtx::PullNotifications);
    }
}

pub(crate) fn message(error: &CtxError) -> String {
    match error {
        CtxError::API(e) => e.message.clone(),
        CtxError::Env(e) => e.message(),
        CtxError::Other(e) => e.message(),
    }
}

pub(crate) fn directory() -> &'static std::path::Path {
    storage::directory()
}

pub(crate) fn finish() {
    platform::drain();
    storage::finish();
}
