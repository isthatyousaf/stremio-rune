//! Browser authentication uses the same Stremio-hosted handoff as Web.
//! Each attempt owns a fresh random state. Leaving its screen cancels
//! polling, and only that attempt's receiver can deliver the result.
use std::time::Duration;

use data_encoding::HEXLOWER;
use serde::Deserialize;
use stremio_core::types::api::AuthRequest;
use tokio::{sync::oneshot, task::JoinHandle};

use crate::{
    Page, State,
    engine::{self, IO},
};

#[derive(Clone, Copy)]
pub(crate) enum Provider {
    Facebook,
    Apple,
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Purpose {
    Login,
    Import,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct User {
    email: Option<String>,
    fb_login_token: Option<String>,
    token: Option<String>,
    sub: Option<String>,
    name: Option<String>,
}

#[derive(Deserialize)]
struct Response {
    user: Option<User>,
}

impl Provider {
    fn site(self) -> &'static str {
        match self {
            Self::Facebook => "https://www.strem.io/login-fb",
            Self::Apple => "https://www.strem.io/login-apple",
        }
    }

    fn parse(self, data: &[u8]) -> Option<AuthRequest> {
        let user = serde_json::from_slice::<Response>(data).ok()?.user?;
        let email = user.email.filter(|s| !s.is_empty())?;
        Some(match self {
            Self::Facebook => AuthRequest::Login {
                email,
                password: user.fb_login_token.filter(|s| !s.is_empty())?,
                facebook: true,
            },
            Self::Apple => AuthRequest::Apple {
                email,
                sub: user.sub.filter(|s| !s.is_empty())?,
                token: user.token.filter(|s| !s.is_empty())?,
                name: user.name.unwrap_or_default(),
            },
        })
    }

    async fn wait(self, address: String) -> Option<AuthRequest> {
        let interval = if cfg!(test) {
            Duration::from_millis(15)
        } else {
            Duration::from_secs(match self {
                Self::Facebook => 1,
                Self::Apple => 2,
            })
        };
        for _ in 0..25 {
            tokio::time::sleep(interval).await;
            if let Some(body) = engine::signin_response(&address).await
                && let Some(auth) = self.parse(&body)
            {
                return Some(auth);
            }
        }
        None
    }
}

pub(crate) struct Attempt {
    purpose: Purpose,
    task: JoinHandle<()>,
    result: oneshot::Receiver<Option<AuthRequest>>,
}

impl Drop for Attempt {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl State {
    pub(crate) fn provider_login(&mut self, provider: Provider, purpose: Purpose) {
        if self.account.waiting || self.session.locked || self.account.provider.is_some() {
            return;
        }
        if purpose == Purpose::Login
            && (self.page != Page::Login || self.core.read().ctx.profile.auth.is_some())
        {
            return;
        }
        let mut bytes = [0; 16];
        if getrandom::fill(&mut bytes).is_err() {
            self.provider_error(purpose, "Could not start sign-in. Try again.");
            return;
        }
        let state = HEXLOWER.encode(&bytes);
        let site = provider.site();
        if !cfg!(test)
            && (rune::is_headless() || open::that_detached(format!("{site}/{state}")).is_err())
        {
            self.provider_error(purpose, "Cannot open the browser.");
            return;
        }
        self.account.error = None;
        self.account.password.clear_and_hide();
        self.account.confirm.clear_and_hide();
        let (send, result) = oneshot::channel();
        let wake = self.wake.clone();
        let address = format!("{site}-get-acc/{state}");
        let task = IO.spawn(async move {
            let response = tokio::time::timeout(Duration::from_secs(120), provider.wait(address))
                .await
                .ok()
                .flatten();
            if send.send(response).is_ok() {
                wake();
            }
        });
        self.account.provider = Some(Attempt {
            purpose,
            task,
            result,
        });
    }

    fn provider_error(&mut self, purpose: Purpose, message: &str) {
        match purpose {
            Purpose::Import => self.tell(message),
            Purpose::Login => self.account.error = Some(message.to_owned()),
        }
    }

    pub(crate) fn cancel_provider(&mut self) {
        self.account.provider = None;
    }

    pub(crate) fn poll_provider(&mut self) -> bool {
        let Some(attempt) = &mut self.account.provider else {
            return false;
        };
        let purpose = attempt.purpose;
        let auth = match attempt.result.try_recv() {
            Ok(value) => value,
            Err(oneshot::error::TryRecvError::Empty) => return false,
            Err(oneshot::error::TryRecvError::Closed) => None,
        };
        self.cancel_provider();
        if self.session.locked || self.account.waiting {
            return true;
        }
        let Some(request) = auth else {
            self.provider_error(
                purpose,
                "Browser sign-in expired or was cancelled. Try again.",
            );
            return true;
        };
        match purpose {
            Purpose::Import => self.import_credentials(request),
            Purpose::Login
                if self.page == Page::Login && self.core.read().ctx.profile.auth.is_none() =>
            {
                self.account.waiting = true;
                self.core
                    .account(stremio_core::runtime::msg::ActionCtx::Authenticate(request));
            }
            Purpose::Login => {}
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incomplete_or_unrelated_responses_never_sign_in() {
        for bytes in [
            b"{}".as_slice(),
            br#"{"user":null}"#,
            br#"{"user":{"email":"a","fbLoginToken":"","token":"x"}}"#,
        ] {
            assert!(Provider::Facebook.parse(bytes).is_none());
            assert!(Provider::Apple.parse(bytes).is_none());
        }
        let apple = br#"{"user":{"email":"a","token":"demo","sub":"id","name":null}}"#;
        assert!(Provider::Facebook.parse(apple).is_none());
        assert!(
            matches!(Provider::Apple.parse(apple), Some(AuthRequest::Apple { name, .. }) if name.is_empty())
        );
    }
}
