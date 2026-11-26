use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use amadeus_daemon::{
    BackendError, BackendEvent, BoxFuture, DaemonConfig, DaemonError, DaemonServer,
    DialogueBackend, ShutdownReason,
};
use amadeus_ipc::{
    Channel, DaemonLock, IpcEnvelope, IpcEvent, MessageRole, ProviderHealthStatus,
    SessionSnapshotMessage, SessionSnapshotPayload, is_valid_hex_token,
};
use amadeus_storage::{
    ProfilePaths, SecretRegistry, SessionRecord, SessionRole, SessionStore, acquire_start_lock,
    atomic_write_restricted, init_profile_tree, is_pid_alive, session_token_totals,
    verify_restricted_permissions,
};
use chrono::Utc;
use futures_util::{SinkExt, StreamExt};
use http::StatusCode;
use tempfile::TempDir;
use tokio::sync::{Barrier, mpsc, oneshot};
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Error as WsError;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_util::sync::CancellationToken;

const TEST_TIMEOUT: Duration = Duration::from_secs(2);

struct StaticMockBackend {
    snapshot: SessionSnapshotPayload,
}

impl StaticMockBackend {
    fn with_messages(messages: Vec<SessionSnapshotMessage>) -> Self {
        Self {
            snapshot: SessionSnapshotPayload {
                messages,
                session_tokens_in: 12,
                session_tokens_out: 34,
                active_model: "mock-model".to_string(),
                active_provider: "mock-provider".to_string(),
            },
        }
    }
}

impl DialogueBackend for StaticMockBackend {
    fn snapshot(&self) -> BoxFuture<'_, SessionSnapshotPayload> {
        let snap = self.snapshot.clone();
        Box::pin(async move { snap })
    }

    fn handle_message<'a>(
        &'a self,
        _request_id: &'a str,
        _channel: Channel,
        text: &'a str,
        events: mpsc::Sender<BackendEvent>,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), BackendError>> {
        let reply = format!("echo:{text}");
        Box::pin(async move {
            let _ = events.send(BackendEvent::Delta(reply.clone())).await;
            let _ = events
                .send(BackendEvent::Done {
                    content: reply,
                    tokens_in: 1,
                    tokens_out: 1,
                    model: "mock-model".to_string(),
                    fallback_used: false,
                })
                .await;
            Ok(())
        })
    }

    fn reset_session(&self) -> BoxFuture<'_, Result<(), BackendError>> {
        Box::pin(async { Ok(()) })
    }

    fn reload_config(&self) -> BoxFuture<'_, Result<(), BackendError>> {
        Box::pin(async { Ok(()) })
    }

    fn flush(&self) -> BoxFuture<'_, Result<(), BackendError>> {
        Box::pin(async { Ok(()) })
    }
}

struct SessionBackedTestBackend {
    session: SessionStore,
    cancel_started_tx: Mutex<Option<oneshot::Sender<()>>>,
    req2_started: Arc<AtomicBool>,
}

impl SessionBackedTestBackend {
    fn new(
        session: SessionStore,
        cancel_started_tx: Option<oneshot::Sender<()>>,
        req2_started: Arc<AtomicBool>,
    ) -> Self {
        Self {
            session,
            cancel_started_tx: Mutex::new(cancel_started_tx),
            req2_started,
        }
    }
}

impl DialogueBackend for SessionBackedTestBackend {
    fn snapshot(&self) -> BoxFuture<'_, SessionSnapshotPayload> {
        let session = self.session.clone();
        Box::pin(async move {
            let records = session.load_active_session().unwrap_or_default();
            let (tokens_in, tokens_out) = session_token_totals(&records);
            let messages = records
                .into_iter()
                .map(|r| SessionSnapshotMessage {
                    id: r.id,
                    ts: r.ts,
                    role: match r.role {
                        SessionRole::User => MessageRole::User,
                        SessionRole::Assistant => MessageRole::Assistant,
                        SessionRole::SystemReset => MessageRole::System,
                    },
                    channel: match r.channel.as_str() {
                        "system" => Channel::System,
                        _ => Channel::Tui,
                    },
                    content: r.content,
                    model: r.model,
                    tokens_in: r.tokens_in,
                    tokens_out: r.tokens_out,
                })
                .collect();
            SessionSnapshotPayload {
                messages,
                session_tokens_in: tokens_in,
                session_tokens_out: tokens_out,
                active_model: "mock-fast".to_string(),
                active_provider: "mock-openrouter".to_string(),
            }
        })
    }

    fn handle_message<'a>(
        &'a self,
        request_id: &'a str,
        channel: Channel,
        text: &'a str,
        events: mpsc::Sender<BackendEvent>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), BackendError>> {
        let req_id = request_id.to_owned();
        let text = text.to_owned();
        Box::pin(async move {
            if text == "cancel me" {
                let _ = events
                    .send(BackendEvent::ProviderStatus {
                        status: ProviderHealthStatus::Ok,
                        provider: "mock-openrouter".to_string(),
                        model: "mock-fast".to_string(),
                        detail: None,
                    })
                    .await;
                let _ = events
                    .send(BackendEvent::Delta("partial".to_string()))
                    .await;
                if let Some(tx) = self
                    .cancel_started_tx
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .take()
                {
                    let _ = tx.send(());
                }
                cancel.cancelled().await;
                return Err(BackendError::Cancelled);
            }

            self.req2_started.store(true, Ordering::SeqCst);
            if cancel.is_cancelled() {
                return Err(BackendError::Cancelled);
            }

            let user_rec = SessionRecord {
                id: format!("{req_id}_u"),
                ts: Utc::now(),
                role: SessionRole::User,
                channel: channel.as_str().to_string(),
                content: text.clone(),
                model: None,
                tokens_in: 0,
                tokens_out: 0,
            };
            self.session.append_record(&user_rec)?;

            let _ = events
                .send(BackendEvent::ProviderStatus {
                    status: ProviderHealthStatus::Ok,
                    provider: "mock-openrouter".to_string(),
                    model: "mock-fast".to_string(),
                    detail: None,
                })
                .await;
            let _ = events.send(BackendEvent::Delta("reply".to_string())).await;

            let assistant_rec = SessionRecord {
                id: format!("{req_id}_a"),
                ts: Utc::now(),
                role: SessionRole::Assistant,
                channel: channel.as_str().to_string(),
                content: "reply".to_string(),
                model: Some("mock-fast".to_string()),
                tokens_in: 5,
                tokens_out: 3,
            };
            self.session.append_record(&assistant_rec)?;

            let _ = events
                .send(BackendEvent::Done {
                    content: "reply".to_string(),
                    tokens_in: 5,
                    tokens_out: 3,
                    model: "mock-fast".to_string(),
                    fallback_used: false,
                })
                .await;
            Ok(())
        })
    }

    fn reset_session(&self) -> BoxFuture<'_, Result<(), BackendError>> {
        let session = self.session.clone();
        Box::pin(async move {
            session.append_reset_marker("system")?;
            Ok(())
        })
    }

    fn reload_config(&self) -> BoxFuture<'_, Result<(), BackendError>> {
        Box::pin(async { Ok(()) })
    }

    fn flush(&self) -> BoxFuture<'_, Result<(), BackendError>> {
        let session = self.session.clone();
        Box::pin(async move {
            session.flush()?;
            Ok(())
        })
    }
}

fn ws_request(port: u16, bearer: Option<&str>, origin: Option<&str>) -> http::Request<()> {
    let mut req = format!("ws://127.0.0.1:{port}/")
        .into_client_request()
        .expect("valid ws uri");
    if let Some(auth) = bearer {
        req.headers_mut()
            .insert(http::header::AUTHORIZATION, auth.parse().unwrap());
    }
    if let Some(orig) = origin {
        req.headers_mut()
            .insert(http::header::ORIGIN, orig.parse().unwrap());
    }
    req
}

async fn recv_envelope(
    ws: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
) -> IpcEnvelope {
    while let Some(frame) = ws.next().await {
        let msg = frame.expect("ws frame");
        match msg {
            WsMessage::Text(text) => {
                return IpcEnvelope::from_json_str(&text).expect("valid ipc envelope");
            }
            WsMessage::Ping(_) | WsMessage::Pong(_) => continue,
            other => panic!("unexpected ws frame: {other:?}"),
        }
    }
    panic!("websocket closed unexpectedly before receiving envelope");
}

#[tokio::test]
async fn contract_ws_bind_origin_bearer_and_lock_cleanup() {
    timeout(TEST_TIMEOUT, async {
        let dir = TempDir::new().unwrap();
        let paths = init_profile_tree(dir.path()).unwrap();
        let registry = SecretRegistry::new();

        let seed_msg = SessionSnapshotMessage {
            id: "msg_1".to_string(),
            ts: Utc::now(),
            role: MessageRole::User,
            channel: Channel::Tui,
            content: "hello kurisu".to_string(),
            model: None,
            tokens_in: 0,
            tokens_out: 0,
        };
        let backend = Arc::new(StaticMockBackend::with_messages(vec![seed_msg.clone()]));
        let handle = DaemonServer::start(DaemonConfig::new(dir.path(), registry.clone()), backend)
            .await
            .expect("daemon starts");

        assert_eq!(handle.addr().ip().to_string(), "127.0.0.1");
        assert!(handle.port() > 0);
        assert!(is_valid_hex_token(handle.token()));
        assert!(paths.daemon_lock().exists());
        verify_restricted_permissions(&paths.daemon_lock()).unwrap();

        let raw_lock = std::fs::read_to_string(paths.daemon_lock()).unwrap();
        let disk_lock = DaemonLock::from_json_str(&raw_lock).unwrap();
        assert_eq!(disk_lock.v, 1);
        assert_eq!(disk_lock.pid, std::process::id());
        assert_eq!(disk_lock.port, handle.port());
        assert_eq!(disk_lock.token, handle.token());

        // Ephemeral token must be registered in SecretRegistry for log redaction.
        let sample = format!("token leaked: {}", handle.token());
        assert_eq!(registry.redact(&sample), "token leaked: [REDACTED]");

        // 1. Origin present (even with valid Bearer, or empty Origin) -> 403 Forbidden.
        let auth_hdr = format!("Bearer {}", handle.token());
        for origin in ["https://evil.example", ""] {
            let err = tokio_tungstenite::connect_async(ws_request(
                handle.port(),
                Some(&auth_hdr),
                Some(origin),
            ))
            .await
            .expect_err("Origin header must be rejected");
            match err {
                WsError::Http(resp) => assert_eq!(resp.status(), StatusCode::FORBIDDEN),
                other => panic!("expected HTTP 403 error, got {other:?}"),
            }
        }

        // 2. Missing or wrong Bearer (without Origin) -> 401 Unauthorized.
        for bad_auth in [
            None,
            Some("Bearer 0000000000000000000000000000000000000000000000000000000000000000"),
        ] {
            let err = tokio_tungstenite::connect_async(ws_request(handle.port(), bad_auth, None))
                .await
                .expect_err("missing/invalid Bearer must be rejected");
            match err {
                WsError::Http(resp) => assert_eq!(resp.status(), StatusCode::UNAUTHORIZED),
                other => panic!("expected HTTP 401 error, got {other:?}"),
            }
        }

        // 3. Valid Bearer without Origin -> connects and receives session.snapshot.
        let (mut ws, _) =
            tokio_tungstenite::connect_async(ws_request(handle.port(), Some(&auth_hdr), None))
                .await
                .expect("valid bearer connects");

        let snap_env = recv_envelope(&mut ws).await;
        match snap_env.decode_event().unwrap() {
            IpcEvent::SessionSnapshot(snap) => {
                assert_eq!(snap.messages.len(), 1);
                assert_eq!(snap.messages[0].content, "hello kurisu");
            }
            other => panic!("expected session.snapshot, got {other:?}"),
        }

        // 4. system.ping -> system.pong with matching request_id.
        let ping = IpcEnvelope::new(
            "req_ping_1",
            Channel::System,
            &IpcEvent::SystemPing(Default::default()),
        )
        .unwrap();
        ws.send(WsMessage::Text(ping.to_json_string().unwrap().into()))
            .await
            .unwrap();
        let pong_env = recv_envelope(&mut ws).await;
        assert_eq!(pong_env.request_id, "req_ping_1");
        match pong_env.decode_event().unwrap() {
            IpcEvent::SystemPong(pong) => assert_eq!(pong.pid, std::process::id()),
            other => panic!("expected system.pong, got {other:?}"),
        }

        // 5. Invalid frame & unsupported Stage 1 channel -> system.error without killing connection.
        ws.send(WsMessage::Text("{not-valid-ipc".into()))
            .await
            .unwrap();
        let err_env = recv_envelope(&mut ws).await;
        assert!(matches!(
            err_env.decode_event().unwrap(),
            IpcEvent::SystemError(_)
        ));

        let voice_ping = IpcEnvelope::new(
            "req_voice_1",
            Channel::Voice,
            &IpcEvent::SystemPing(Default::default()),
        )
        .unwrap();
        ws.send(WsMessage::Text(voice_ping.to_json_string().unwrap().into()))
            .await
            .unwrap();
        let voice_err = recv_envelope(&mut ws).await;
        assert_eq!(voice_err.request_id, "req_voice_1");
        assert!(matches!(
            voice_err.decode_event().unwrap(),
            IpcEvent::SystemError(e) if e.code == "unsupported_channel"
        ));

        drop(ws);
        let reason = handle.shutdown().await.unwrap();
        assert_eq!(reason, ShutdownReason::SignalOrRequested);
        assert!(!paths.daemon_lock().exists());
    })
    .await
    .expect("test 1 timed out");
}

#[tokio::test]
async fn contract_startup_race_lock_and_pid_liveness() {
    timeout(TEST_TIMEOUT, async {
        // Sub-case A: Concurrent startup race with Barrier(2) -> 1 winner, 1 AlreadyRunning.
        let dir_a = TempDir::new().unwrap();
        let paths_a = init_profile_tree(dir_a.path()).unwrap();
        let barrier = Arc::new(Barrier::new(2));

        let start_one = |b: Arc<Barrier>, home: PathBuf| async move {
            b.wait().await;
            let backend = Arc::new(StaticMockBackend::with_messages(Vec::new()));
            DaemonServer::start(DaemonConfig::new(home, SecretRegistry::new()), backend).await
        };

        let (res1, res2) = tokio::join!(
            start_one(barrier.clone(), dir_a.path().to_path_buf()),
            start_one(barrier, dir_a.path().to_path_buf())
        );

        let winner = match (res1, res2) {
            (Ok(h), Err(DaemonError::AlreadyRunning { pid, port }))
            | (Err(DaemonError::AlreadyRunning { pid, port }), Ok(h)) => {
                assert_eq!(pid, std::process::id());
                assert_eq!(port, h.port());
                h
            }
            (r1, r2) => panic!(
                "expected 1 winner + 1 AlreadyRunning, got ({}, {})",
                r1.is_ok(),
                r2.is_ok()
            ),
        };

        let raw = std::fs::read_to_string(paths_a.daemon_lock()).unwrap();
        let on_disk = DaemonLock::from_json_str(&raw).unwrap();
        assert_eq!(on_disk, *winner.daemon_lock());
        winner.shutdown().await.unwrap();
        assert!(!paths_a.daemon_lock().exists());

        // Sub-case B: Stale daemon.lock with guaranteed-dead OS PID is replaced cleanly.
        let dir_b = TempDir::new().unwrap();
        let paths_b: ProfilePaths = init_profile_tree(dir_b.path()).unwrap();

        #[cfg(windows)]
        let mut child = Command::new("cmd").args(["/C", "exit 0"]).spawn().unwrap();
        #[cfg(unix)]
        let mut child = Command::new("true").spawn().unwrap();

        let dead_pid = child.id();
        let status = child.wait().unwrap();
        assert!(status.success());
        assert!(!is_pid_alive(dead_pid));

        let stale_token = "a".repeat(64);
        let stale_lock = DaemonLock::new(dead_pid, 65432, stale_token.clone()).unwrap();
        atomic_write_restricted(
            &paths_b.daemon_lock(),
            stale_lock.to_json_pretty().unwrap().as_bytes(),
        )
        .unwrap();

        // Also verify daemon.start.lock serializes startup until released.
        let guard = acquire_start_lock(&paths_b.daemon_start_lock()).unwrap();
        let (done_tx, done_rx) = oneshot::channel();
        let home_b = dir_b.path().to_path_buf();
        tokio::spawn(async move {
            let backend = Arc::new(StaticMockBackend::with_messages(Vec::new()));
            let res =
                DaemonServer::start(DaemonConfig::new(home_b, SecretRegistry::new()), backend)
                    .await;
            let _ = done_tx.send(res);
        });
        drop(guard);

        let handle_b = done_rx.await.unwrap().expect("stale lock replaced");
        assert_eq!(handle_b.daemon_lock().pid, std::process::id());
        assert_ne!(handle_b.token(), stale_token);
        handle_b.shutdown().await.unwrap();
        assert!(!paths_b.daemon_lock().exists());
    })
    .await
    .expect("test 2 timed out");
}

#[tokio::test]
async fn contract_broadcast_queue_cancel_and_restart_recovery() {
    timeout(TEST_TIMEOUT, async {
        let dir = TempDir::new().unwrap();
        let paths = init_profile_tree(dir.path()).unwrap();
        let store1 = SessionStore::open(paths.current_jsonl()).unwrap();

        let (started_tx, started_rx) = oneshot::channel::<()>();
        let req2_started = Arc::new(AtomicBool::new(false));
        let backend1 = Arc::new(SessionBackedTestBackend::new(
            store1,
            Some(started_tx),
            req2_started.clone(),
        ));

        let (restart_tx, restart_rx) = oneshot::channel::<PathBuf>();
        let restart_tx_cell = Arc::new(Mutex::new(Some(restart_tx)));
        let mut cfg1 = DaemonConfig::new(dir.path(), SecretRegistry::new());
        cfg1.restart_hook = Some(Arc::new(move |home, _pid| {
            if let Some(tx) = restart_tx_cell
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .take()
            {
                let _ = tx.send(home.to_path_buf());
            }
            Ok(())
        }));

        let handle1 = DaemonServer::start(cfg1, backend1).await.unwrap();
        let lock1 = handle1.daemon_lock().clone();
        let auth1 = format!("Bearer {}", lock1.token);

        let (mut ws1, _) =
            tokio_tungstenite::connect_async(ws_request(lock1.port, Some(&auth1), None))
                .await
                .unwrap();
        let (mut ws2, _) =
            tokio_tungstenite::connect_async(ws_request(lock1.port, Some(&auth1), None))
                .await
                .unwrap();

        // Both clients receive initial empty session.snapshot.
        assert!(matches!(
            recv_envelope(&mut ws1).await.decode_event().unwrap(),
            IpcEvent::SessionSnapshot(_)
        ));
        assert!(matches!(
            recv_envelope(&mut ws2).await.decode_event().unwrap(),
            IpcEvent::SessionSnapshot(_)
        ));

        // Client 1 sends req_1 ("cancel me"); wait until backend emits delta & awaits cancel.
        let send1 = IpcEnvelope::new(
            "req_1",
            Channel::Tui,
            &IpcEvent::ChatSend(amadeus_ipc::ChatSendPayload {
                text: "cancel me".to_string(),
            }),
        )
        .unwrap();
        ws1.send(WsMessage::Text(send1.to_json_string().unwrap().into()))
            .await
            .unwrap();
        started_rx.await.unwrap();

        // Both clients observe provider.status + chat.delta for req_1.
        for ws in [&mut ws1, &mut ws2] {
            let ev1 = recv_envelope(ws).await.decode_event().unwrap();
            assert!(matches!(ev1, IpcEvent::ProviderStatus(_)));
            let ev2 = recv_envelope(ws).await;
            assert_eq!(ev2.request_id, "req_1");
            assert!(matches!(
                ev2.decode_event().unwrap(),
                IpcEvent::ChatDelta(d) if d.delta == "partial"
            ));
        }

        // Queue req_2 ("persist me") behind active req_1, then cancel req_1.
        assert!(!req2_started.load(Ordering::SeqCst));
        let send2 = IpcEnvelope::new(
            "req_2",
            Channel::Tui,
            &IpcEvent::ChatSend(amadeus_ipc::ChatSendPayload {
                text: "persist me".to_string(),
            }),
        )
        .unwrap();
        ws1.send(WsMessage::Text(send2.to_json_string().unwrap().into()))
            .await
            .unwrap();

        let cancel1 = IpcEnvelope::new(
            "req_cancel_1",
            Channel::Tui,
            &IpcEvent::ChatCancel(amadeus_ipc::ChatCancelPayload {
                target_request_id: Some("req_1".to_string()),
            }),
        )
        .unwrap();
        ws1.send(WsMessage::Text(cancel1.to_json_string().unwrap().into()))
            .await
            .unwrap();

        // Both clients observe req_1 cancellation error, then req_2 status + delta + done.
        for ws in [&mut ws1, &mut ws2] {
            let cancelled = recv_envelope(ws).await;
            assert_eq!(cancelled.request_id, "req_1");
            match cancelled.decode_event().unwrap() {
                IpcEvent::SystemError(e) => assert_eq!(e.code, "cancelled"),
                other => panic!("expected cancelled system.error, got {other:?}"),
            }

            let status2 = recv_envelope(ws).await.decode_event().unwrap();
            assert!(matches!(status2, IpcEvent::ProviderStatus(_)));

            let delta2 = recv_envelope(ws).await;
            assert_eq!(delta2.request_id, "req_2");
            assert!(matches!(
                delta2.decode_event().unwrap(),
                IpcEvent::ChatDelta(d) if d.delta == "reply"
            ));

            let done2 = recv_envelope(ws).await;
            assert_eq!(done2.request_id, "req_2");
            match done2.decode_event().unwrap() {
                IpcEvent::ChatDone(d) => {
                    assert_eq!(d.content, "reply");
                    assert_eq!(d.tokens_in, 5);
                    assert_eq!(d.tokens_out, 3);
                }
                other => panic!("expected chat.done, got {other:?}"),
            }
        }

        // Trigger graceful system.restart.
        let restart_req = IpcEnvelope::new(
            "req_restart_1",
            Channel::System,
            &IpcEvent::SystemRestart(Default::default()),
        )
        .unwrap();
        ws1.send(WsMessage::Text(
            restart_req.to_json_string().unwrap().into(),
        ))
        .await
        .unwrap();

        for ws in [&mut ws1, &mut ws2] {
            let env = recv_envelope(ws).await;
            assert!(matches!(
                env.decode_event().unwrap(),
                IpcEvent::SystemRestarting(_)
            ));
        }

        let restarted_home = restart_rx.await.unwrap();
        assert_eq!(restarted_home, dir.path());
        assert_eq!(handle1.wait().await.unwrap(), ShutdownReason::Restart);

        // Start Daemon 2 on the same home_dir; it restores current.jsonl into session.snapshot.
        let store2 = SessionStore::open(paths.current_jsonl()).unwrap();
        let backend2 = Arc::new(SessionBackedTestBackend::new(
            store2,
            None,
            Arc::new(AtomicBool::new(false)),
        ));
        let handle2 = DaemonServer::start(
            DaemonConfig::new(dir.path(), SecretRegistry::new()),
            backend2,
        )
        .await
        .unwrap();
        assert_ne!(handle2.token(), lock1.token);

        let auth2 = format!("Bearer {}", handle2.token());
        let (mut ws3, _) =
            tokio_tungstenite::connect_async(ws_request(handle2.port(), Some(&auth2), None))
                .await
                .unwrap();

        match recv_envelope(&mut ws3).await.decode_event().unwrap() {
            IpcEvent::SessionSnapshot(snap) => {
                assert_eq!(snap.messages.len(), 2);
                assert_eq!(snap.messages[0].content, "persist me");
                assert_eq!(snap.messages[1].content, "reply");
                assert_eq!(snap.session_tokens_in, 5);
                assert_eq!(snap.session_tokens_out, 3);
            }
            other => panic!("expected restored session.snapshot, got {other:?}"),
        }

        // Reset session clears active snapshot across connected clients.
        let reset_req = IpcEnvelope::new(
            "req_reset_1",
            Channel::System,
            &IpcEvent::SessionReset(Default::default()),
        )
        .unwrap();
        ws3.send(WsMessage::Text(reset_req.to_json_string().unwrap().into()))
            .await
            .unwrap();
        match recv_envelope(&mut ws3).await.decode_event().unwrap() {
            IpcEvent::SessionSnapshot(snap) => {
                assert!(snap.messages.is_empty());
                assert_eq!(snap.session_tokens_in, 0);
                assert_eq!(snap.session_tokens_out, 0);
            }
            other => panic!("expected empty session.snapshot after reset, got {other:?}"),
        }

        drop(ws3);
        handle2.shutdown().await.unwrap();
        assert!(!paths.daemon_lock().exists());
    })
    .await
    .expect("test 3 timed out");
}
