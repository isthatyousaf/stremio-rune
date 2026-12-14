//! Opt-in desktop account check. This process has no normal application
//! window, profile store, add-on transport, playback or external integrations.
//! The HTTP boundary allows only Stremio link login and named account reads.
use super::{Engine, Field};
use crate::account::{qr, stremio_signin_link};
use http::Method;
use rune::{
    Align, App, AppSpec, Color, Cursor, Cx, El, Key, Pixels, TextStyle, Tx, col, el, row, text,
};
use serde::Serialize;
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use stremio_core::{
    constants::LIBRARY_COLLECTION_NAME,
    models::common::Loadable,
    runtime::{
        EnvError, RuntimeEvent,
        msg::{Action, ActionCtx, ActionLink, ActionLoad, Event},
    },
    types::{api::AuthRequest, profile::UserId},
};
use url::Url;

static ENABLED: AtomicBool = AtomicBool::new(false);
static LIBRARY_ROWS: AtomicUsize = AtomicUsize::new(usize::MAX);

// Core deliberately skips library records it cannot deserialize. Count the
// wire entries without keeping a second copy of the account data.
pub(super) fn library_response(data: &[u8]) {
    use stremio_core::types::api::APIResult;
    if let Ok(APIResult::Ok(rows)) =
        serde_json::from_slice::<APIResult<Vec<serde::de::IgnoredAny>>>(data)
    {
        LIBRARY_ROWS.store(rows.len(), Ordering::Relaxed);
    }
}

pub(super) fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

// This flag is set before the first Core operation and never switched off.
// Do not let a service redirect a login or account request elsewhere.
pub(super) fn allowed_body(
    method: &Method,
    url: &Url,
    body: &impl Serialize,
) -> Result<Option<Vec<u8>>, EnvError> {
    let blocked = || EnvError::Fetch("Unavailable in a read-only account check".into());
    if url.scheme() != "https"
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(blocked());
    }
    if method == Method::GET
        && url.host_str() == Some("link.stremio.com")
        && matches!(url.path(), "/api/v2/create" | "/api/v2/read")
    {
        return Ok(None);
    }
    if method != Method::POST || url.host_str() != Some("api.strem.io") || url.query().is_some() {
        return Err(blocked());
    }
    let bytes = match url.path() {
        "/api/loginWithToken" | "/api/getUser" => serde_json::to_vec(body)?,
        "/api/addonCollectionGet" => {
            let mut data = serde_json::to_value(body)?;
            if !data["authKey"].is_string() {
                return Err(blocked());
            }
            data["update"] = false.into();
            serde_json::to_vec(&data)?
        }
        "/api/datastoreGet"
            if serde_json::to_value(body)?["collection"] == LIBRARY_COLLECTION_NAME =>
        {
            serde_json::to_vec(body)?
        }
        _ => return Err(blocked()),
    };
    Ok(Some(bytes))
}

enum Phase {
    Link {
        image: Option<Pixels>,
        next: Instant,
    },
    SigningIn,
    Refresh {
        uid: UserId,
        addons: Vec<Url>,
        account_ok: bool,
        addons_ok: bool,
        library_ok: bool,
    },
    Finished(&'static str),
}

struct Check {
    engine: Option<Engine>,
    phase: Phase,
    deadline: Instant,
}

const PASSED: &str = "Sign-in, library and add-on refresh passed.";
const EXPIRED: &str = "This sign-in link expired. Request another link to try again.";

impl Check {
    fn new(engine: Engine) -> Self {
        let mut check = Self {
            engine: Some(engine),
            phase: Phase::SigningIn,
            deadline: Instant::now(),
        };
        check.link();
        check
    }

    fn link(&mut self) {
        if let Some(engine) = &self.engine {
            engine.send(Field::Link, Action::Unload);
            engine.load(Field::Link, ActionLoad::Link);
            self.phase = Phase::Link {
                image: None,
                next: Instant::now(),
            };
            self.deadline = Instant::now() + Duration::from_secs(120);
        }
    }

    fn finish(&mut self, result: &'static str) {
        // Drop the model, including the login and any configured URLs.
        self.engine = None;
        self.phase = Phase::Finished(result);
        eprintln!("Account check: {result}");
    }

    fn poll(&mut self, _dt: f64, tx: &mut Tx) -> bool {
        if matches!(self.phase, Phase::Finished(_)) {
            return false;
        }
        let now = Instant::now();
        if now >= self.deadline {
            if matches!(self.phase, Phase::Link { .. }) {
                if let Some(engine) = &self.engine {
                    engine.send(Field::Link, Action::Unload);
                }
                self.phase = Phase::Finished(EXPIRED);
                eprintln!("Account check: link expired");
            } else {
                self.finish("The account service did not respond in time.");
            }
            return true;
        }
        tx.wake_after(self.deadline - now);
        let mut changed = false;
        while let Some(update) = self.engine.as_ref().and_then(Engine::next) {
            changed = true;
            if let RuntimeEvent::CoreEvent(event) = update {
                self.event(event);
            }
        }
        if let Phase::Link { image, next } = &mut self.phase
            && let Some(engine) = &self.engine
        {
            let model = engine.read();
            if let Some(Loadable::Ready(data)) = &model.link.data {
                let token = data.auth_key.clone();
                drop(model);
                engine.send(Field::Link, Action::Unload);
                self.phase = Phase::SigningIn;
                self.deadline = now + Duration::from_secs(90);
                tx.wake_after(self.deadline - now);
                engine.account(ActionCtx::Authenticate(AuthRequest::LoginWithToken {
                    token,
                }));
                return true;
            }
            match &model.link.code {
                Some(Loadable::Ready(code)) if stremio_signin_link(&code.link) => {
                    if image.is_none() {
                        *image = qr(&code.link);
                        eprintln!("Account check: link ready");
                    }
                    let read = now >= *next && !matches!(model.link.data, Some(Loadable::Loading));
                    drop(model);
                    if read {
                        *next = now + Duration::from_secs(3);
                        engine.send(Field::Link, Action::Link(ActionLink::ReadData));
                    }
                    tx.wake_after(
                        next.saturating_duration_since(now)
                            .max(Duration::from_secs(1)),
                    );
                }
                Some(Loadable::Err(_) | Loadable::Ready(_)) => {
                    drop(model);
                    self.finish("Could not obtain a valid Stremio sign-in link.");
                }
                _ => {}
            }
        }
        changed
    }

    fn event(&mut self, event: Event) {
        let Some(engine) = &self.engine else {
            return;
        };
        match event {
            Event::UserAuthenticated { .. } => {
                let m = engine.read();
                let Some(uid) = m
                    .ctx
                    .profile
                    .uid()
                    .filter(|uid| m.ctx.library.uid.as_ref() == Some(uid))
                else {
                    drop(m);
                    return self.finish("The library and profile did not match.");
                };
                if m.ctx.profile.addons_locked {
                    drop(m);
                    return self.finish("Signed in, but Stremio did not return the add-on list.");
                }
                let expected = LIBRARY_ROWS.load(Ordering::Relaxed);
                if expected != m.ctx.library.items.len() {
                    drop(m);
                    return self.finish("Some library records were missing or duplicated.");
                }
                let addons = m
                    .ctx
                    .profile
                    .addons
                    .iter()
                    .map(|a| a.transport_url.clone())
                    .collect();
                drop(m);
                self.phase = Phase::Refresh {
                    uid,
                    addons,
                    account_ok: false,
                    addons_ok: false,
                    library_ok: false,
                };
                engine.account(ActionCtx::PullUserFromAPI { token: None });
                engine.account(ActionCtx::PullAddonsFromAPI);
                eprintln!("Account check: signed in");
            }
            Event::Error { source, .. } => match *source {
                Event::UserAuthenticated { .. } => {
                    self.finish("Stremio could not complete sign-in.")
                }
                Event::UserLibraryMissing { .. } => {
                    self.finish("Stremio could not load the library.")
                }
                Event::AddonsPulledFromAPI { .. } | Event::UserPulledFromAPI { .. } => {
                    self.finish("The second account read failed.")
                }
                _ => {}
            },
            _ => {
                let Phase::Refresh {
                    uid,
                    addons,
                    account_ok,
                    addons_ok,
                    library_ok,
                } = &mut self.phase
                else {
                    return;
                };
                match event {
                    Event::UserPulledFromAPI { uid: current } => {
                        if current.as_ref() != Some(&*uid)
                            || engine.read().ctx.profile.uid().as_ref() != Some(&*uid)
                        {
                            return self.finish("The profile changed during verification.");
                        }
                        *account_ok = true;
                    }
                    Event::UserLibraryMissing {
                        library_missing: false,
                    } => *library_ok = true,
                    Event::AddonsPulledFromAPI { .. } => {
                        if engine
                            .read()
                            .ctx
                            .profile
                            .addons
                            .iter()
                            .map(|a| &a.transport_url)
                            .ne(addons.iter())
                        {
                            return self
                                .finish("The two add-on lists differed. No changes were sent.");
                        }
                        *addons_ok = true;
                    }
                    _ => {}
                }
                if *account_ok && *addons_ok && *library_ok {
                    self.finish(PASSED);
                }
            }
        }
    }
}

fn view(s: &Check, cx: &mut Cx<Check>) -> El {
    let (w, h) = cx.window_size();
    let u = (w / 40.).min(h / 37.).clamp(10., 16.);
    let fg = Color::srgb(0xffffff);
    let label = |title: &str, size, weight| {
        text(title.to_owned())
            .font(TextStyle::new(u * size, weight))
            .color(fg)
            .wrap()
            .align(Align::Center)
            .max_w(34. * u)
    };
    let button = |title: &str| {
        row()
            .role("button")
            .label(title.to_owned())
            .cursor(Cursor::Pointer)
            .focusable(true)
            .press_on_return()
            .radius(2. * u)
            .px(1.6 * u)
            .h(3.2 * u)
            .center()
            .fill(fg.alpha(0.12))
            .hover(fg.alpha(0.25))
            .child(label(title, 1., 600.))
    };
    let mut panel = col()
        .w_full()
        .h_full()
        .center()
        .padding(2. * u)
        .gap(1.1 * u)
        .directional_focus()
        .linear_gradient(
            41f32.to_radians(),
            [(0., Color::srgb(0x0c0b11)), (1., Color::srgb(0x1a173e))],
        )
        .child(label("Stremio account check", 1.75, 700.))
        .child(label("Read-only · No saved credentials", 1., 500.).color(fg.alpha(0.75)));
    let mut buttons = row().key("check-actions").gap(u).center();
    match &s.phase {
        Phase::Link {
            image: Some(image), ..
        } => {
            let instructions = "Scan the QR code or open Stremio to authorize a temporary sign-in. Rune will check your profile, library and add-on list.";
            panel = panel
                .child(el().key("check-qr").size(15. * u, 15. * u).pixels(image))
                .child(label(instructions, 1., 500.));
            buttons = buttons.child(
                button("Open Stremio")
                    .key("open-stremio")
                    .autofocus()
                    .fill(Color::srgb(0x7b5bf5))
                    .on_press(|s: &mut Check| {
                        if !rune::is_headless()
                            && !cfg!(test)
                            && let Some(engine) = &s.engine
                            && let Some(Loadable::Ready(code)) = &engine.read().link.code
                            && stremio_signin_link(&code.link)
                        {
                            let _ = open::that_detached(&code.link);
                        }
                    }),
            );
        }
        Phase::Link { .. } => panel = panel.child(label("Requesting a sign-in link…", 1.1, 500.)),
        Phase::SigningIn => {
            panel = panel.child(label("Signing in and loading your library…", 1.1, 500.))
        }
        Phase::Refresh { .. } => {
            panel = panel.child(label(
                "Checking your profile and refreshing add-ons…",
                1.1,
                500.,
            ))
        }
        Phase::Finished(result) => {
            panel = panel.child(label(result, 1.2, 600.));
            if s.engine.is_some() {
                buttons = buttons.child(
                    button("New link")
                        .autofocus()
                        .fill(Color::srgb(0x7b5bf5))
                        .on_press(Check::link),
                );
            }
        }
    }
    panel.child(
        buttons.child(
            button("Close")
                .key("close")
                .on_press(|_: &mut Check, tx: &mut Tx| tx.quit()),
        ),
    )
}

pub(crate) fn run() -> anyhow::Result<()> {
    if rune::is_headless() {
        anyhow::bail!("The read-only sign-in requires a desktop window.");
    }
    ENABLED.store(true, Ordering::Relaxed);
    let engine = Engine::start(true)?;
    let spec = AppSpec {
        min_size: Some((440., 410.)),
        fonts: &[include_bytes!("../../assets/PlusJakartaSans.ttf")],
        families: ("Plus Jakarta Sans", "ui-monospace"),
        poll: Some(Check::poll),
        on_key: Some(|_, e, tx| {
            if e.is_command('q') || e.key == Key::Escape {
                tx.quit();
                true
            } else {
                false
            }
        }),
        ..AppSpec::without_init("Stremio Rune · Read-only account check", (640., 600.), view)
    };
    let app = App::new(spec).app_id("org.stremio.Rune.AccountCheck");
    let handle = app.handle();
    app.init(move || {
        engine.listen(Arc::new(move || handle.wake()));
        Check::new(engine)
    })
    .run();
    super::finish();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn account_check_only_permits_the_link_and_account_read_endpoints() {
        let post = |address: &str| {
            allowed_body(
                &Method::POST,
                &Url::parse(address).unwrap(),
                &json!({
                    "authKey":"fixture","collection":"libraryItem","update":true
                }),
            )
        };
        for path in [
            "addonCollectionSet",
            "datastorePut",
            "logout",
            "saveUser",
            "register",
            "deleteUser",
            "premiumPrefs/importAccount",
            "events",
            "login",
        ] {
            assert!(post(&format!("https://api.strem.io/api/{path}")).is_err());
        }
        for address in [
            "http://api.strem.io/api/getUser",
            "https://api.strem.io:8443/api/getUser",
            "https://api.strem.io.example.org/api/getUser",
            "https://example.org/api/getUser",
            "https://api.strem.io/api/getUser?other",
            "https://api.strem.io@localhost/api/getUser",
        ] {
            assert!(post(address).is_err());
        }
        let raw = post("https://api.strem.io/api/addonCollectionGet")
            .unwrap()
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&raw).unwrap()["update"],
            false
        );
        assert!(post("https://api.strem.io/api/datastoreGet").is_ok());
        assert!(
            allowed_body(
                &Method::POST,
                &"https://api.strem.io/api/datastoreGet".parse().unwrap(),
                &json!({"collection":"other"})
            )
            .is_err()
        );
        for url in [
            "https://addon.invalid/manifest.json",
            "http://127.0.0.1:11470/settings",
            "https://link.stremio.com/api/v2/write",
        ] {
            assert!(allowed_body(&Method::GET, &url.parse().unwrap(), &()).is_err());
        }
    }

    #[test]
    #[ignore = "uses a separate process for the read-only environment and in-memory store"]
    fn read_only_login_with_synthetic_account() {
        ENABLED.store(true, Ordering::Relaxed);
        let engine = Engine::start(true).unwrap();
        engine.listen(Arc::new(|| {}));
        let mut app = rune::Runtime::new(
            Check::new(engine),
            view,
            (640., 600.),
            rune::Env::new(true, 1.),
        );
        let start = Instant::now();
        loop {
            let mut done = false;
            app.update(|s, tx| {
                s.poll(0., tx);
                if let Phase::Finished(result) = s.phase {
                    assert_eq!(result, PASSED);
                    assert!(s.engine.is_none());
                    done = true;
                }
            });
            app.frame(0.);
            if done {
                break;
            }
            assert!(start.elapsed() < Duration::from_secs(6));
            std::thread::park_timeout(Duration::from_millis(5));
        }
        super::super::platform::drain();
        let files = super::super::directory()
            .read_dir()
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect::<Vec<_>>();
        assert_eq!(files, ["app.lock"]);
        let requests = super::super::auth_test::REQUESTS.lock().unwrap();
        for (url, body) in requests.iter() {
            let url: Url = url.parse().unwrap();
            assert!(matches!(
                url.path(),
                "/api/v2/create"
                    | "/api/v2/read"
                    | "/api/loginWithToken"
                    | "/api/getUser"
                    | "/api/addonCollectionGet"
                    | "/api/datastoreGet"
            ));
            if url.path() == "/api/addonCollectionGet" {
                assert_eq!(body["update"], false);
            }
        }
        assert_eq!(
            requests
                .iter()
                .filter(|(url, _)| url.ends_with("/api/addonCollectionGet"))
                .count(),
            2
        );
        assert!(
            requests
                .iter()
                .any(|(url, _)| url.ends_with("/api/datastoreGet"))
        );
    }
}
