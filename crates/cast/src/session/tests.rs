//! Protocol tests against a scripted in-memory receiver; nothing leaves the process.

use super::*;
use crate::{IdleReason, PlayerState};
use std::future::Future;
use tokio::io::{DuplexStream, ReadHalf, WriteHalf, duplex, split};

const DMR_STATUS: &str = r#"{"applications": [{"appId": "CC1AD845", "displayName": "Default Media Receiver",
    "sessionId": "app-1", "transportId": "web-7"}], "volume": {"level": 0.5, "muted": false}}"#;

struct MockDevice<S = DuplexStream> {
    reader: ReadHalf<S>,
    writer: WriteHalf<S>,
}

impl<S: AsyncRead + AsyncWrite> MockDevice<S> {
    async fn recv_any(&mut self) -> CastMessage {
        proto::read_frame(&mut self.reader)
            .await
            .expect("sender message")
    }

    /// Next non-heartbeat message, checked against namespace, destination and type.
    async fn expect(&mut self, namespace: &str, destination: &str, kind: &str) -> Value {
        let msg = loop {
            let msg = self.recv_any().await;
            if msg.namespace != NS_HEARTBEAT {
                break msg;
            }
        };
        let payload = msg.payload();
        assert_eq!(
            (
                msg.namespace.as_str(),
                msg.destination_id.as_str(),
                payload["type"].as_str()
            ),
            (namespace, destination, Some(kind)),
            "{payload}"
        );
        assert_eq!(msg.source_id, SENDER);
        payload
    }

    async fn send(&mut self, source: &str, namespace: &str, payload: Value) {
        let msg = CastMessage::json(source, "*", namespace, &payload);
        proto::write_frame(&mut self.writer, &msg).await.unwrap();
    }

    async fn reply(&mut self, request: &Value, source: &str, namespace: &str, mut payload: Value) {
        payload["requestId"] = request["requestId"].clone();
        self.send(source, namespace, payload).await;
    }

    /// Expects one request and answers it with `reply`; returns the request.
    async fn answer(
        &mut self,
        namespace: &str,
        destination: &str,
        kind: &str,
        reply: Value,
    ) -> Value {
        let request = self.expect(namespace, destination, kind).await;
        self.reply(&request, destination, namespace, reply).await;
        request
    }
}

fn receiver_status(status: &str) -> Value {
    json!({"type": "RECEIVER_STATUS", "status": serde_json::from_str::<Value>(status).unwrap()})
}

fn media_status(session: i64, state: &str) -> Value {
    json!({"type": "MEDIA_STATUS", "status": [{"mediaSessionId": session, "playerState": state,
        "currentTime": 0.0, "media": {"contentId": "http://h/v.mp4", "duration": 100.0}}]})
}

/// Runs a session call while the mock device plays its part.
async fn with_device<T, D>(
    call: impl Future<Output = T>,
    device: impl Future<Output = D>,
) -> (T, D) {
    tokio::join!(call, device)
}

async fn connected(initial_status: &str) -> (CastSession, MockDevice) {
    connected_with_buffer(initial_status, 64 * 1024).await
}

async fn connected_with_buffer(initial_status: &str, buffer: usize) -> (CastSession, MockDevice) {
    let (local, remote) = duplex(buffer);
    let (reader, writer) = split(remote);
    let mut device = MockDevice { reader, writer };
    let status = receiver_status(initial_status);
    let (session, device) = with_device(CastSession::start(local), async move {
        device.expect(NS_CONNECTION, RECEIVER, "CONNECT").await;
        device
            .answer(NS_RECEIVER, RECEIVER, "GET_STATUS", status)
            .await;
        device
    })
    .await;
    (session.unwrap(), device)
}

async fn playing() -> (CastSession, MockDevice) {
    let (session, device) = connected(DMR_STATUS).await;
    let (result, device) = with_device(
        session.load(&Media::new("http://h/v.mp4", "video/mp4")),
        async move {
            let mut device = device;
            device.expect(NS_CONNECTION, "web-7", "CONNECT").await;
            device
                .answer(NS_MEDIA, "web-7", "LOAD", media_status(9, "PLAYING"))
                .await;
            device
        },
    )
    .await;
    result.unwrap();
    (session, device)
}

#[tokio::test]
async fn connect_reads_receiver_status() {
    let (session, _device) = connected(r#"{"volume": {"level": 0.3, "muted": true}}"#).await;
    let status = session.current_status();
    assert_eq!(status.connection, Connection::Connected);
    assert_eq!((status.volume.level, status.volume.muted), (0.3, true));
    assert_eq!(status.app, None);
}

#[tokio::test]
async fn load_launches_default_media_receiver_with_metadata() {
    let (session, mut device) = connected(r#"{"volume": {"level": 0.5}}"#).await;
    let media = Media {
        title: Some("Big Buck Bunny".into()),
        subtitle: Some("S1E2".into()),
        image: Some("https://img/poster.jpg".into()),
        start_time: 42.0,
        subtitles: vec![SubtitleTrack {
            url: "http://h/en.vtt".into(),
            language: Some("en".into()),
            name: None,
        }],
        active_subtitle: Some(0),
        ..Media::new("http://h/v.mp4", "video/mp4")
    };
    let (result, _device) = with_device(session.load(&media), async move {
        let launch = device
            .answer(NS_RECEIVER, RECEIVER, "LAUNCH", receiver_status(DMR_STATUS))
            .await;
        assert_eq!(launch["appId"], DEFAULT_MEDIA_RECEIVER);
        device.expect(NS_CONNECTION, "web-7", "CONNECT").await;
        let load = device
            .answer(NS_MEDIA, "web-7", "LOAD", media_status(9, "BUFFERING"))
            .await;
        assert_eq!(load["sessionId"], "app-1");
        assert_eq!(
            (load["autoplay"].clone(), load["currentTime"].clone()),
            (json!(true), json!(42.0))
        );
        assert_eq!(load["activeTrackIds"], json!([1]));
        let m = &load["media"];
        assert_eq!(
            (m["contentId"].as_str(), m["contentType"].as_str()),
            (Some("http://h/v.mp4"), Some("video/mp4"))
        );
        assert_eq!(m["streamType"], "BUFFERED");
        assert_eq!(m["metadata"]["title"], "Big Buck Bunny");
        assert_eq!(m["metadata"]["subtitle"], "S1E2");
        assert_eq!(
            m["metadata"]["images"],
            json!([{"url": "https://img/poster.jpg"}])
        );
        assert_eq!(m["tracks"][0]["trackContentId"], "http://h/en.vtt");
        assert_eq!(m["tracks"][0]["language"], "en");
        device
    })
    .await;
    result.unwrap();
    let media = session.current_status().media.unwrap();
    assert_eq!(
        (media.session_id, media.player_state, media.duration),
        (9, PlayerState::Buffering, Some(100.0))
    );
}

#[tokio::test(start_paused = true)]
async fn launch_waits_for_the_app_in_a_later_status() {
    let (session, mut device) = connected("{}").await;
    let (result, _device) = with_device(
        session.load(&Media::new("http://h/v.mp4", "video/mp4")),
        async move {
            let launch = device.expect(NS_RECEIVER, RECEIVER, "LAUNCH").await;
            device
                .reply(&launch, RECEIVER, NS_RECEIVER, receiver_status("{}"))
                .await;
            tokio::time::sleep(Duration::from_secs(2)).await;
            device
                .send(RECEIVER, NS_RECEIVER, receiver_status(DMR_STATUS))
                .await;
            device.expect(NS_CONNECTION, "web-7", "CONNECT").await;
            device
                .answer(NS_MEDIA, "web-7", "LOAD", media_status(1, "PLAYING"))
                .await;
            device
        },
    )
    .await;
    result.unwrap();
}

#[tokio::test]
async fn controls_target_the_current_media_session() {
    let (session, device) = playing().await;
    let (results, mut device) = with_device(
        async {
            [
                session.pause().await,
                session.seek(-3.0).await,
                session.set_subtitle(None).await,
                session.stop().await,
            ]
        },
        async move {
            let mut device = device;
            let pause = device
                .answer(NS_MEDIA, "web-7", "PAUSE", media_status(9, "PAUSED"))
                .await;
            assert_eq!(pause["mediaSessionId"], 9);
            let seek = device
                .answer(NS_MEDIA, "web-7", "SEEK", media_status(9, "PAUSED"))
                .await;
            assert_eq!(seek["currentTime"], 0.0);
            let tracks = device
                .answer(
                    NS_MEDIA,
                    "web-7",
                    "EDIT_TRACKS_INFO",
                    media_status(9, "PAUSED"),
                )
                .await;
            assert_eq!(tracks["activeTrackIds"], json!([]));
            let mut idle = media_status(9, "IDLE");
            idle["status"][0]["idleReason"] = json!("CANCELLED");
            device.answer(NS_MEDIA, "web-7", "STOP", idle).await;
            device
        },
    )
    .await;
    assert_eq!(results, [Ok(()), Ok(()), Ok(()), Ok(())]);
    assert_eq!(
        session.current_status().media.unwrap().idle_reason,
        Some(IdleReason::Cancelled)
    );

    let (result, _device) = with_device(session.set_volume(1.5), async move {
        let request = device.expect(NS_RECEIVER, RECEIVER, "SET_VOLUME").await;
        assert_eq!(request["volume"], json!({"level": 1.0}));
        device
            .reply(
                &request,
                RECEIVER,
                NS_RECEIVER,
                receiver_status(
                    r#"{"volume": {"level": 1.0, "muted": false}, "applications": []}"#,
                ),
            )
            .await;
        device
    })
    .await;
    result.unwrap();
    let status = session.current_status();
    assert_eq!((status.volume.level, status.app), (1.0, None));
}

#[tokio::test]
async fn device_errors_become_typed_errors() {
    let (session, device) = connected(DMR_STATUS).await;
    let (result, device) = with_device(
        session.load(&Media::new("http://h/x.mkv", "video/x-matroska")),
        async move {
            let mut device = device;
            device.expect(NS_CONNECTION, "web-7", "CONNECT").await;
            device
                .answer(
                    NS_MEDIA,
                    "web-7",
                    "LOAD",
                    json!({"type": "LOAD_FAILED", "detailedErrorCode": 104}),
                )
                .await;
            device
        },
    )
    .await;
    assert_eq!(result, Err(Error::LoadFailed("LOAD_FAILED (104)".into())));
    assert_eq!(session.pause().await, Err(Error::NoMedia));

    let (result, _device) = with_device(session.set_muted(true), async move {
        let mut device = device;
        let reply = json!({"type": "INVALID_REQUEST", "reason": "INVALID_COMMAND"});
        device
            .answer(NS_RECEIVER, RECEIVER, "SET_VOLUME", reply)
            .await;
        device
    })
    .await;
    let reason = "INVALID_REQUEST (INVALID_COMMAND)".into();
    assert_eq!(
        result,
        Err(Error::Rejected {
            request: "SET_VOLUME".into(),
            reason
        })
    );
}

#[tokio::test]
async fn unsolicited_updates_are_published() {
    let (session, mut device) = playing().await;
    let mut status = session.status();
    status.mark_unchanged();
    let mut update = media_status(9, "PAUSED");
    update["status"][0]["currentTime"] = json!(30.0);
    device.send("web-7", NS_MEDIA, update).await;
    status.changed().await.unwrap();
    let media = status.borrow_and_update().media.clone().unwrap();
    assert_eq!(
        (media.player_state, media.current_time),
        (PlayerState::Paused, 30.0)
    );

    device
        .send(
            "web-7",
            NS_MEDIA,
            json!({"type": "ERROR", "requestId": 0, "detailedErrorCode": 905}),
        )
        .await;
    let status = status
        .wait_for(|s| s.error.is_some())
        .await
        .unwrap()
        .clone();
    assert_eq!(status.error.as_deref(), Some("ERROR (905)"));

    device
        .send("web-7", NS_CONNECTION, json!({"type": "CLOSE"}))
        .await;
    session
        .status()
        .wait_for(|s| s.media.is_none())
        .await
        .unwrap();
    assert_eq!(session.play().await, Err(Error::NoMedia));
}

#[tokio::test(start_paused = true)]
async fn heartbeats_are_sent_and_answered() {
    let (_session, mut device) = connected("{}").await;
    device
        .send(RECEIVER, NS_HEARTBEAT, json!({"type": "PING"}))
        .await;
    let pong = device.recv_any().await;
    assert_eq!(
        (pong.namespace.as_str(), pong.payload()["type"].as_str()),
        (NS_HEARTBEAT, Some("PONG"))
    );
    let start = Instant::now();
    let ping = device.recv_any().await;
    assert_eq!(
        (
            ping.destination_id.as_str(),
            ping.payload()["type"].as_str()
        ),
        (RECEIVER, Some("PING"))
    );
    assert_eq!(start.elapsed(), HEARTBEAT);
}

#[tokio::test(start_paused = true)]
async fn silent_device_is_disconnected() {
    let (session, _device) = connected("{}").await;
    let mut status = session.status();
    let disconnected = status.wait_for(|s| s.connection != Connection::Connected);
    let status = timeout(Duration::from_secs(60), disconnected)
        .await
        .expect("heartbeat timeout")
        .unwrap()
        .clone();
    let error = Some("the device stopped responding".into());
    assert_eq!(status.connection, Connection::Disconnected { error });
    assert_eq!(session.play().await, Err(Error::Disconnected));
}

#[tokio::test(start_paused = true)]
async fn device_that_stops_reading_is_disconnected() {
    // Room for the handshake and one heartbeat; the next write blocks.
    let (session, _device) = connected_with_buffer("{}", 100).await;
    let mut status = session.status();
    let disconnected = status.wait_for(|s| s.connection != Connection::Connected);
    let status = timeout(Duration::from_secs(60), disconnected)
        .await
        .expect("write timeout")
        .unwrap()
        .clone();
    let error = Some("the device stopped reading".into());
    assert_eq!(status.connection, Connection::Disconnected { error });
}

#[tokio::test(start_paused = true)]
async fn unanswered_requests_time_out() {
    let (session, mut device) = connected("{}").await;
    tokio::spawn(async move {
        loop {
            let msg = device.recv_any().await;
            if msg.payload()["type"] == "PING" {
                device
                    .send(RECEIVER, NS_HEARTBEAT, json!({"type": "PONG"}))
                    .await;
            }
        }
    });
    assert_eq!(session.set_volume(0.2).await, Err(Error::Timeout));
    assert_eq!(session.current_status().connection, Connection::Connected);
}

#[tokio::test]
async fn closed_stream_fails_pending_requests() {
    let (session, device) = connected("{}").await;
    let (result, ()) = with_device(session.set_muted(true), async move {
        let mut device = device;
        device.expect(NS_RECEIVER, RECEIVER, "SET_VOLUME").await;
        drop(device);
    })
    .await;
    assert_eq!(result, Err(Error::Disconnected));
    let status = session
        .status()
        .wait_for(|s| s.connection != Connection::Connected)
        .await
        .unwrap()
        .clone();
    let error = Some("the device closed the connection".into());
    assert_eq!(status.connection, Connection::Disconnected { error });
}

#[tokio::test]
async fn disconnect_stops_only_our_app_and_closes_channels() {
    let (session, device) = playing().await;
    let ((), mut device) = with_device(session.disconnect(true), async move {
        let mut device = device;
        let stop = device
            .answer(NS_RECEIVER, RECEIVER, "STOP", receiver_status("{}"))
            .await;
        assert_eq!(stop["sessionId"], "app-1");
        device.expect(NS_CONNECTION, "web-7", "CLOSE").await;
        device.expect(NS_CONNECTION, RECEIVER, "CLOSE").await;
        device
    })
    .await;
    assert_eq!(
        session.current_status().connection,
        Connection::Disconnected { error: None }
    );
    assert!(
        proto::read_frame(&mut device.reader).await.is_err(),
        "stream is shut down"
    );

    let other_app =
        r#"{"applications": [{"appId": "233637DE", "sessionId": "yt", "transportId": "yt-1"}]}"#;
    let (session, device) = connected(other_app).await;
    let ((), _device) = with_device(session.disconnect(true), async move {
        let mut device = device;
        device.expect(NS_CONNECTION, RECEIVER, "CLOSE").await;
        device
    })
    .await;
}

#[tokio::test]
async fn dropping_all_handles_closes_the_media_channel_too() {
    let (session, mut device) = playing().await;
    let clone = session.clone();
    drop(session);
    drop(clone);
    let mut closed = vec![device.expect(NS_CONNECTION, "web-7", "CLOSE").await];
    closed.push(device.expect(NS_CONNECTION, RECEIVER, "CLOSE").await);
    assert_eq!(closed.len(), 2);
}

#[tokio::test]
async fn connects_over_tls_to_a_self_signed_loopback_device() {
    use std::sync::Arc;
    use tokio_rustls::rustls::{ServerConfig, crypto::aws_lc_rs, pki_types::PrivateKeyDer};

    let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let key = PrivateKeyDer::try_from(cert.signing_key.serialize_der()).unwrap();
    let config = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert.cert.der().clone()], key)
        .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let (reader, writer) = split(acceptor.accept(tcp).await.unwrap());
        let mut device = MockDevice { reader, writer };
        device.expect(NS_CONNECTION, RECEIVER, "CONNECT").await;
        device
            .answer(
                NS_RECEIVER,
                RECEIVER,
                "GET_STATUS",
                receiver_status(r#"{"volume": {"level": 0.5}}"#),
            )
            .await;
    });
    // The unbound IPv6 loopback fails first, then IPv4 succeeds.
    let target = Device {
        id: "test".into(),
        name: "Test".into(),
        model: None,
        addresses: vec!["::1".parse().unwrap(), "127.0.0.1".parse().unwrap()],
        port,
        capabilities: None,
    };
    let session = CastSession::connect(&target).await.unwrap();
    assert_eq!(session.current_status().volume.level, 0.5);
    server.await.unwrap();
}
