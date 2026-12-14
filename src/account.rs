mod provider;
mod session;
pub(crate) use provider::{Provider, Purpose};
mod sync;
pub(crate) use session::{Launch, Session, current, has_profiles};
pub(crate) use sync::FocusSync;

use std::time::{Duration, Instant};

use qrcode::QrCode;
use rune::{Pixels, SecretInput, TextEdit, Tx};
use stremio_core::{
    models::common::Loadable,
    runtime::msg::{Action, ActionCtx, ActionLink, ActionLoad},
    types::{
        api::AuthRequest,
        profile::{GDPRConsent, UserId},
    },
};

use crate::{State, engine::Field};

#[derive(Default)]
pub(crate) struct Account {
    pub email: TextEdit,
    pub password: SecretInput,
    pub confirm: SecretInput,
    pub registering: bool,
    pub terms: bool,
    pub privacy: bool,
    pub marketing: bool,
    pub error: Option<String>,
    pub waiting: bool,
    pub link: Option<Link>,
    pub provider: Option<provider::Attempt>,
    pub switch_to: Option<UserId>,
}

pub(crate) struct Link {
    open_browser: bool,
    start: Instant,
    next: Instant,
    pub qr: Option<Pixels>,
}

pub(crate) fn stremio_signin_link(link: &str) -> bool {
    let Ok(url) = url::Url::parse(link) else {
        return false;
    };
    url.scheme() == "https"
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && url.host_str().is_some_and(|host| {
            matches!(host, "strem.io" | "stremio.com")
                || host.ends_with(".strem.io")
                || host.ends_with(".stremio.com")
        })
}

impl State {
    pub(crate) fn logout(&mut self) {
        if self.account.waiting {
            return;
        }
        // Logout removes the keyring entry for every profile on this account.
        if self.core.has_pending_addon_edits() {
            self.popup("pending-logout");
            return;
        }
        self.finish_logout();
    }

    pub(crate) fn finish_logout(&mut self) {
        self.menu = None;
        if self.account.waiting {
            return;
        }
        // Core clears the model synchronously. Its UserLoggedOut notification
        // resets the UI later, so hold new logins until account_changed runs.
        self.account.waiting = true;
        self.session.launch = None;
        self.close_link();
        self.cancel_provider();
        self.core.account(ActionCtx::Logout);
    }

    pub(crate) fn login(&mut self) {
        if self.account.waiting {
            return;
        }
        let a = &mut self.account;
        let email = a.email.text.trim().to_owned();
        if !email.contains('@') || a.password.is_empty() {
            a.error = Some("Enter your email and password.".into());
            return;
        }
        let request = if a.registering {
            if !a
                .password
                .expose_secret(|p| a.confirm.expose_secret(|c| c == p))
            {
                a.error = Some("Passwords do not match.".into());
                return;
            }
            if !(a.terms && a.privacy) {
                a.error = Some("Read and accept the terms and privacy policy to sign up.".into());
                return;
            }
            AuthRequest::Register {
                email,
                password: a.password.expose_secret(str::to_owned),
                gdpr_consent: GDPRConsent {
                    tos: a.terms,
                    privacy: a.privacy,
                    marketing: a.marketing,
                    from: Some("desktop".into()),
                },
            }
        } else {
            AuthRequest::Login {
                email,
                password: a.password.expose_secret(str::to_owned),
                facebook: false,
            }
        };
        a.waiting = true;
        a.error = None;
        a.password.clear_and_hide();
        a.confirm.clear_and_hide();
        self.core.account(ActionCtx::Authenticate(request));
    }

    pub(crate) fn link_login(&mut self, open_browser: bool) {
        if self.account.waiting {
            return;
        }
        self.account.error = None;
        self.account.password.clear_and_hide();
        self.account.confirm.clear_and_hide();
        self.account.link = Some(Link {
            open_browser,
            start: Instant::now(),
            next: Instant::now(),
            qr: None,
        });
        self.core.load(Field::Link, ActionLoad::Link);
    }

    pub(crate) fn close_link(&mut self) {
        if self.account.link.take().is_some() {
            self.core.send(Field::Link, Action::Unload);
        }
    }

    pub(crate) fn check_link(&mut self, tx: &mut Tx) -> bool {
        let Some(link) = &mut self.account.link else {
            return false;
        };
        let now = Instant::now();
        if link.start.elapsed() >= Duration::from_secs(120) {
            self.close_link();
            self.account.error = Some("This sign-in link expired. Request a new one.".into());
            return true;
        }
        let model = self.core.read();
        if let Some(Loadable::Ready(data)) = &model.link.data {
            let token = data.auth_key.clone();
            drop(model);
            self.close_link();
            self.account.waiting = true;
            self.core
                .account(ActionCtx::Authenticate(AuthRequest::LoginWithToken {
                    token,
                }));
            return true;
        }
        match &model.link.code {
            Some(Loadable::Ready(code)) => {
                if !stremio_signin_link(&code.link) {
                    drop(model);
                    self.close_link();
                    self.account.error = Some("Stremio returned an invalid sign-in link.".into());
                    return true;
                }
                let browser = std::mem::take(&mut link.open_browser).then(|| code.link.clone());
                if link.qr.is_none() {
                    link.qr = qr(&code.link);
                }
                let read = now >= link.next && !matches!(model.link.data, Some(Loadable::Loading));
                drop(model);
                if read {
                    link.next = now + Duration::from_secs(3);
                    self.core
                        .send(Field::Link, Action::Link(ActionLink::ReadData));
                }
                tx.wake_after(
                    link.next
                        .saturating_duration_since(now)
                        .max(Duration::from_secs(1)),
                );
                if let Some(url) = browser {
                    self.external(&url);
                }
            }
            Some(Loadable::Err(_)) => {
                drop(model);
                self.close_link();
                self.account.error = Some(
                    "Could not get a sign-in link. Check your connection and try again.".into(),
                );
                return true;
            }
            _ => {}
        }
        false
    }

    pub(crate) fn switch_profile(&mut self) {
        if self.account.waiting {
            return;
        }
        if let Some(id) = self.account.switch_to.clone() {
            let (required, master) = {
                let m = self.core.read();
                let Some(p) = m.profiles.profiles.iter().find(|p| p.id == id && !p.locked) else {
                    return;
                };
                (
                    p.has_pin,
                    p.is_master == Some(true) && m.ctx.profile.master_key.is_some(),
                )
            };
            if required
                && !self
                    .account
                    .password
                    .expose_secret(|s| s.len() == 4 && s.bytes().all(|b| b.is_ascii_digit()))
            {
                self.account.error = Some("Enter a four-digit PIN.".into());
                return;
            }
            self.account.waiting = true;
            self.account.error = None;
            let pin = required.then(|| self.account.password.expose_secret(str::to_owned));
            let profile_id = (!master).then_some(id);
            self.account.password.clear_and_hide();
            self.core
                .account(ActionCtx::SwitchProfile { profile_id, pin });
        }
    }

    pub(crate) fn account_changed(&mut self) {
        self.close_link();
        self.focus_sync = Default::default();
        self.art = crate::Artwork::for_profile(
            self.wake.clone(),
            self.ephemeral,
            &self.core.read().ctx.profile,
        );
        self.account = Account::default();
        self.settings = Default::default();
        self.device = crate::device::Device::new(&self.core.read().ctx.profile);
        self.board = Default::default();
        self.index = None;
        self.reset_service();
        for field in [
            Field::Export,
            Field::Search,
            Field::Details,
            Field::Board,
            Field::Discover,
            Field::Library,
            Field::Watching,
            Field::Calendar,
            Field::Addon,
            Field::Remote,
            Field::Installed,
            Field::Profiles,
            Field::Player,
            Field::Guide,
            Field::LiveResume,
        ] {
            self.core.send(field, Action::Unload);
        }
        self.torrent_pending = false;
        self.addons = Default::default();
        self.menu = None;
        self.toast = None;
        self.start_session();
        self.core.account(ActionCtx::PullNotifications);
    }

    pub(crate) fn reset_password(&mut self) {
        let email = {
            let m = self.core.read();
            m.ctx
                .profile
                .auth
                .as_ref()
                .map_or(self.account.email.text.trim(), |a| &a.user.email)
                .to_owned()
        };
        if let Some(url) = password_reset_url(&email) {
            self.external(&url);
        } else {
            self.account.error = Some("Enter your email to reset your password.".into());
        }
    }

    pub(crate) fn external(&mut self, link: &str) {
        if rune::is_headless() || cfg!(test) {
            return;
        }
        match url::Url::parse(link) {
            Ok(url)
                if matches!(url.scheme(), "http" | "https")
                    && url.has_host()
                    && url.username().is_empty()
                    && url.password().is_none() =>
            {
                if open::that_detached(url.as_str()).is_err() {
                    self.tell("Cannot open the browser.");
                }
            }
            _ => self.tell("This link is not a web address."),
        }
    }
}

fn password_reset_url(email: &str) -> Option<String> {
    let (user, domain) = email.split_once('@')?;
    if user.is_empty()
        || domain.is_empty()
        || domain.contains('@')
        || email.chars().any(char::is_whitespace)
    {
        return None;
    }
    let address = percent_encoding::utf8_percent_encode(email, percent_encoding::NON_ALPHANUMERIC);
    Some(format!("https://www.strem.io/reset-password/{address}"))
}

pub(crate) fn gravatar_for(email: &str) -> Option<String> {
    use sha2::{Digest, Sha256};
    let email = email.trim().to_lowercase();
    let (name, domain) = email.split_once('@')?;
    if name.is_empty()
        || domain.is_empty()
        || domain.contains('@')
        || email.chars().any(char::is_whitespace)
    {
        return None;
    }
    Some(data_encoding::HEXLOWER.encode(&Sha256::digest(email.as_bytes())))
}

pub(crate) fn gravatar_hash(value: &str) -> Option<String> {
    let url = url::Url::parse(value).ok()?;
    let host = url.host_str()?;
    if url.scheme() != "https" || !(host == "gravatar.com" || host.ends_with(".gravatar.com")) {
        return None;
    }
    let hash = url.path().strip_prefix("/avatar/")?.split('.').next()?;
    (hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| hash.to_ascii_lowercase())
}

pub(crate) fn qr(link: &str) -> Option<Pixels> {
    let code = QrCode::new(link.as_bytes()).ok()?;
    let width = code.width() + 8;
    let mut bytes = Vec::with_capacity(width * width * 4 * 16);
    for y in 0..width * 4 {
        for x in 0..width * 4 {
            let dark = (4..width - 4).contains(&(x / 4))
                && (4..width - 4).contains(&(y / 4))
                && code[(x / 4 - 4, y / 4 - 4)] == qrcode::Color::Dark;
            let c = if dark { 0 } else { 255 };
            bytes.extend_from_slice(&[c, c, c, 255]);
        }
    }
    Some(Pixels::from_rgba(
        (width * 4) as u32,
        (width * 4) as u32,
        bytes,
    ))
}

#[cfg(test)]
mod tests {
    use super::stremio_signin_link;
    #[test]
    fn account_links_encode_addresses_and_gravatar_normalizes_case() {
        let url = super::password_reset_url("a+b#c@example.invalid").unwrap();
        assert_eq!(
            url,
            "https://www.strem.io/reset-password/a%2Bb%23c%40example%2Einvalid"
        );
        assert_eq!(super::password_reset_url(" @x"), None);
        let hash = super::gravatar_for("  Demo@example.invalid ").unwrap();
        assert_eq!(
            Some(hash.clone()),
            super::gravatar_for("demo@EXAMPLE.invalid")
        );
        assert_eq!(hash.len(), 64);
        assert_eq!(
            super::gravatar_hash(&format!("https://gravatar.com/avatar/{hash}?s=512")),
            Some(hash)
        );
    }

    #[test]
    fn sign_in_uses_stremio_https_links_only() {
        assert!(stremio_signin_link("https://link.stremio.com/EXAMPLE"));
        assert!(stremio_signin_link(
            "https://www.strem.io/link?code=EXAMPLE"
        ));
        assert!(!stremio_signin_link("http://link.stremio.com/EXAMPLE"));
        assert!(!stremio_signin_link("https://unstremio.com/EXAMPLE"));
        assert!(!stremio_signin_link(
            "https://stremio.com@other.invalid/EXAMPLE"
        ));
    }

    #[test]
    fn link_code_includes_a_quiet_zone() {
        let image = super::qr("https://www.stremio.com/link").unwrap();
        image
            .with_rgba(|w, h, rgba| {
                assert_eq!(w, h);
                assert!(rgba[..(w as usize) * 16 * 4].iter().all(|b| *b == 255));
                assert!(rgba.contains(&0));
            })
            .unwrap();
    }
}
