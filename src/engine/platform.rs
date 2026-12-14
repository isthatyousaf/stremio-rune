use std::{
    future::Future,
    sync::{LazyLock, OnceLock},
    time::Duration,
};

use chrono::{DateTime, Utc};
use futures::FutureExt;
use http::{Method, Request};
use reqwest::{Client, Response, redirect};
use serde::{Deserialize, Serialize};
use stremio_core::{
    models::{ctx::Ctx, streaming_server::StreamingServer},
    runtime::{ConditionalSend, Env, EnvError, EnvFuture, TryEnvFuture},
    types::remote_config::ClientInfo,
};
use tokio::{runtime::Runtime, sync::mpsc};

use super::{check, storage::store};

pub(crate) struct Desktop;

// Env's static callbacks also run on Rune and decoder threads, outside Tokio.
pub(crate) static IO: LazyLock<Runtime> = LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .thread_name("stremio-io")
        .enable_all()
        .build()
        .expect("create the Stremio worker pool")
});

type Work = EnvFuture<'static, ()>;
static SEQUENTIAL: OnceLock<mpsc::UnboundedSender<Work>> = OnceLock::new();

pub(super) fn drain() {
    if let Some(queue) = SEQUENTIAL.get() {
        let (done, wait) = std::sync::mpsc::channel();
        let _ = queue.send(
            async move {
                let _ = done.send(());
            }
            .boxed(),
        );
        let _ = wait.recv_timeout(Duration::from_secs(5));
    }
}

fn client(policy: redirect::Policy) -> Client {
    Client::builder()
        .user_agent(concat!(
            "Stremio-Rune/",
            env!("CARGO_PKG_VERSION"),
            " (Linux)"
        ))
        .timeout(Duration::from_secs(30))
        .connect_timeout(Duration::from_secs(8))
        .pool_max_idle_per_host(8)
        .redirect(policy)
        .build()
        .expect("build HTTPS client")
}

pub(crate) static GET: LazyLock<Client> = LazyLock::new(|| client(redirect::Policy::limited(8)));
static LOCAL: LazyLock<Client> = LazyLock::new(|| {
    Client::builder()
        .no_proxy()
        .redirect(redirect::Policy::none())
        .timeout(Duration::from_secs(30))
        .build()
        .expect("build local service client")
});
// Keep account request bodies and hosted sign-in polls on their original endpoint.
static NO_REDIRECT: LazyLock<Client> = LazyLock::new(|| client(redirect::Policy::none()));

fn network_error(error: reqwest::Error) -> EnvError {
    let message = if error.is_timeout() {
        "Request timed out"
    } else if error.is_connect() {
        "Unable to connect to the server"
    } else {
        "Unable to complete request"
    };
    EnvError::Fetch(message.into())
}

pub(crate) async fn bounded(mut response: Response, limit: usize) -> Result<Vec<u8>, EnvError> {
    let too_large = || EnvError::Fetch("Response exceeds the size limit".into());
    if response
        .content_length()
        .is_some_and(|len| len > limit as u64)
    {
        return Err(too_large());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(network_error)? {
        if chunk.len() > limit - bytes.len() {
            return Err(too_large());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

async fn send<T: Serialize>(request: Request<T>) -> Result<Response, EnvError> {
    let (parts, body) = request.into_parts();
    let get = parts.method == Method::GET;
    let url = url::Url::parse(&parts.uri.to_string())
        .map_err(|_| EnvError::Fetch("Invalid address".into()))?;
    let checking = check::enabled();
    let body = if checking {
        check::allowed_body(&parts.method, &url, &body)?
    } else if get {
        None
    } else {
        Some(serde_json::to_vec(&body)?)
    };
    let client = if checking {
        &*NO_REDIRECT
    } else if super::server::downloader(&url).map_err(|e| EnvError::Fetch(e.into()))? {
        &*LOCAL
    } else if !get
        || url.host_str() == Some("link.stremio.com")
        || (url.host_str() == Some("www.strem.io") && url.path().starts_with("/login-"))
    {
        &*NO_REDIRECT
    } else {
        &*GET
    };
    let mut req = client.request(parts.method, url).headers(parts.headers);
    if let Some(body) = body
        && body != b"null"
    {
        req = req
            .header(http::header::CONTENT_TYPE, "application/json")
            .body(body);
    }
    #[cfg(test)]
    {
        let request = req.build().map_err(network_error)?;
        if super::visual::enabled() {
            let data = super::visual::read(request.url())
                .await
                .ok_or_else(|| EnvError::Fetch("No local fixture".into()))?;
            Ok(http::Response::builder()
                .header(http::header::CONTENT_TYPE, "application/json")
                .body(data)
                .expect("static content type")
                .into())
        } else if super::auth_test::allow_service(request.url()) {
            LOCAL.execute(request).await.map_err(network_error)
        } else {
            Ok(super::auth_test::reply(request).await)
        }
    }
    #[cfg(not(test))]
    {
        req.send().await.map_err(network_error)
    }
}

pub(crate) async fn signin_response(address: &str) -> Option<Vec<u8>> {
    let response = send(Request::get(address).body(()).ok()?).await.ok()?;
    if !response.status().is_success() {
        return None;
    }
    bounded(response, 64 * 1024).await.ok()
}

impl Env for Desktop {
    fn fetch<In, Out>(request: Request<In>) -> TryEnvFuture<Out>
    where
        In: Serialize + ConditionalSend + 'static,
        Out: for<'de> Deserialize<'de> + ConditionalSend + 'static,
    {
        async move {
            let check_library = check::enabled() && request.uri().path() == "/api/datastoreGet";
            let response = send(request).await?;
            let status = response.status();
            let data = bounded(response, 64 * 1024 * 1024).await?;
            if check_library {
                check::library_response(&data);
            }
            // Stremio also sends typed API errors on non-2xx responses.
            serde_json::from_slice(&data).map_err(|error| {
                if status.is_success() {
                    EnvError::Serde(format!(
                        "Invalid response at line {}, column {}",
                        error.line(),
                        error.column()
                    ))
                } else {
                    EnvError::Fetch(format!("Unexpected HTTP status code {}", status.as_u16()))
                }
            })
        }
        .boxed()
    }

    fn fetch_text(request: Request<()>) -> TryEnvFuture<String> {
        async move {
            let response = send(request)
                .await?
                .error_for_status()
                .map_err(network_error)?;
            String::from_utf8(bounded(response, 16 * 1024 * 1024).await?)
                .map_err(|_| EnvError::Serde("Expected UTF-8 text".into()))
        }
        .boxed()
    }

    fn get_storage<T: for<'de> Deserialize<'de> + ConditionalSend + 'static>(
        key: &str,
    ) -> TryEnvFuture<Option<T>> {
        if check::enabled() {
            return std::future::ready(Ok(None)).boxed();
        }
        let key = key.to_owned();
        async move {
            tokio::task::spawn_blocking(move || {
                store()
                    .read(&key)?
                    .map(|bytes| {
                        serde_json::from_slice(&bytes).map_err(|_| {
                            EnvError::StorageReadError(format!("Cannot read {key} data"))
                        })
                    })
                    .transpose()
            })
            .await
            .map_err(|_| EnvError::StorageUnavailable)?
        }
        .boxed()
    }

    fn set_storage<T: Serialize>(key: &str, value: Option<&T>) -> TryEnvFuture<()> {
        if check::enabled() {
            return std::future::ready(Ok(())).boxed();
        }
        let key = key.to_owned();
        let data = value
            .map(|v| {
                if key == stremio_core::constants::PROFILE_STORAGE_KEY {
                    store().drafts.encode(v)
                } else {
                    serde_json::to_vec(v)
                }
            })
            .transpose();
        async move {
            let bytes = data?;
            tokio::task::spawn_blocking(move || store().write(&key, bytes.as_deref()))
                .await
                .map_err(|_| EnvError::StorageUnavailable)?
        }
        .boxed()
    }

    fn exec_concurrent<F: Future<Output = ()> + ConditionalSend + 'static>(future: F) {
        IO.spawn(future);
    }

    fn exec_sequential<F: Future<Output = ()> + ConditionalSend + 'static>(future: F) {
        let queue = SEQUENTIAL.get_or_init(|| {
            let (tx, mut rx) = mpsc::unbounded_channel::<Work>();
            IO.spawn(async move {
                while let Some(work) = rx.recv().await {
                    work.await;
                }
            });
            tx
        });
        let _ = queue.send(future.boxed());
    }

    fn now() -> DateTime<Utc> {
        Utc::now()
    }

    fn client_info() -> ClientInfo {
        ClientInfo {
            platform: "desktop".into(),
            os: Some("linux".into()),
            app_version: Some(env!("CARGO_PKG_VERSION").into()),
            ..Default::default()
        }
    }

    fn flush_analytics() -> EnvFuture<'static, ()> {
        std::future::ready(()).boxed()
    }
    fn analytics_context(_: &Ctx, _: &StreamingServer, _: &str) -> serde_json::Value {
        serde_json::Value::Null
    }

    #[cfg(debug_assertions)]
    fn log(_: String) {}
}
