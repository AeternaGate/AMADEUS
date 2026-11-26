use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use amadeus_core::{BackendError, BackendEvent, CoreBackend, CoreHooks, DialogueBackend};
use amadeus_ipc::Channel;
use amadeus_providers::ProviderEndpointConfig;
use amadeus_storage::{
    AmadeusConfig, Language, LimitsConfig, LimitsPreset, ProviderRolesConfig, ProvidersConfig,
    SecretsConfig, SessionRecord, SessionRole, SessionStore, init_profile_tree,
};
use chrono::Utc;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

const TEST_TIMEOUT: Duration = Duration::from_secs(2);

async fn spawn_chat_mock(
    status: u16,
    reply_text: &'static str,
) -> (String, Arc<AtomicUsize>, Arc<std::sync::Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let bodies = Arc::new(std::sync::Mutex::new(Vec::new()));
    let hits_clone = hits.clone();
    let bodies_clone = bodies.clone();

    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let hits = hits_clone.clone();
            let bodies = bodies_clone.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let header_end = loop {
                    let n = match stream.read(&mut tmp).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => n,
                    };
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break pos + 4;
                    }
                };
                let hdr = String::from_utf8_lossy(&buf[..header_end]);
                let content_len = hdr
                    .split("\r\n")
                    .find_map(|line| {
                        let (k, v) = line.split_once(':')?;
                        if k.trim().eq_ignore_ascii_case("content-length") {
                            v.trim().parse::<usize>().ok()
                        } else {
                            None
                        }
                    })
                    .unwrap_or(0);
                while buf.len() - header_end < content_len {
                    let n = match stream.read(&mut tmp).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    buf.extend_from_slice(&tmp[..n]);
                }
                let body_str = String::from_utf8_lossy(
                    &buf[header_end..buf.len().min(header_end + content_len)],
                )
                .to_string();
                hits.fetch_add(1, Ordering::SeqCst);
                bodies.lock().unwrap().push(body_str);

                if status != 200 {
                    let body = r#"{"error":"down"}"#;
                    let resp = format!(
                        "HTTP/1.1 {status} Error\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                    let _ = stream.shutdown().await;
                    return;
                }

                let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n";
                let _ = stream.write_all(head.as_bytes()).await;
                let ev1 = format!(
                    "data: {}\n\n",
                    serde_json::json!({
                        "choices": [{"delta": {"content": reply_text}}],
                        "usage": {"prompt_tokens": 11, "completion_tokens": 4}
                    })
                );
                let _ = stream.write_all(ev1.as_bytes()).await;
                let _ = stream.write_all(b"data: [DONE]\n\n").await;
                let _ = stream.shutdown().await;
            });
        }
    });

    (format!("http://127.0.0.1:{}/v1", addr.port()), hits, bodies)
}

#[tokio::test]
async fn contract_slash_commands_zero_tokens_and_clear() {
    timeout(TEST_TIMEOUT, async {
        let dir = TempDir::new().unwrap();
        let paths = init_profile_tree(dir.path()).unwrap();
        let session = SessionStore::open(paths.current_jsonl()).unwrap();

        session
            .append_record(&SessionRecord {
                id: "seed_1".to_string(),
                ts: Utc::now(),
                role: SessionRole::User,
                channel: "tui".to_string(),
                content: "old question".to_string(),
                model: None,
                tokens_in: 0,
                tokens_out: 0,
            })
            .unwrap();

        let (endpoint, hits, _) = spawn_chat_mock(200, "should not run").await;
        let mut cfg = AmadeusConfig::new_default(Language::Ru, "Amadeus");
        cfg.providers.offline_fallback_local = false;
        cfg.save(&paths.amadeus_toml()).unwrap();

        let restart_called = Arc::new(AtomicBool::new(false));
        let quit_called = Arc::new(AtomicBool::new(false));
        let r_flag = restart_called.clone();
        let q_flag = quit_called.clone();

        let backend = CoreBackend::with_endpoints(
            paths.clone(),
            session.clone(),
            cfg,
            SecretsConfig::default(),
            ProviderEndpointConfig {
                openrouter_endpoint: endpoint,
                ..Default::default()
            },
        )
        .unwrap()
        .with_hooks(CoreHooks {
            on_restart: Some(Arc::new(move || r_flag.store(true, Ordering::SeqCst))),
            on_quit: Some(Arc::new(move || q_flag.store(true, Ordering::SeqCst))),
        });

        for cmd in [
            "/help",
            "/status",
            "/model meta-llama/llama-3-8b:free",
            "/clear",
            "/restart",
            "/quit",
        ] {
            let (tx, mut rx) = mpsc::channel(8);
            backend
                .handle_message("cmd_req", Channel::Tui, cmd, tx, CancellationToken::new())
                .await
                .unwrap();
            let mut got_done = false;
            while let Some(ev) = rx.recv().await {
                if let BackendEvent::Done {
                    tokens_in,
                    tokens_out,
                    ..
                } = ev
                {
                    assert_eq!(tokens_in, 0);
                    assert_eq!(tokens_out, 0);
                    got_done = true;
                }
            }
            assert!(got_done, "command {cmd} must emit Done");
        }

        // Zero external/mock HTTP requests made for slash commands.
        assert_eq!(hits.load(Ordering::SeqCst), 0);
        assert!(restart_called.load(Ordering::SeqCst));
        assert!(quit_called.load(Ordering::SeqCst));

        // /clear resets active session snapshot.
        let snap = backend.snapshot().await;
        assert!(snap.messages.is_empty());

        // /model persisted into amadeus.toml.
        let reloaded = AmadeusConfig::load(&paths.amadeus_toml()).unwrap();
        assert_eq!(reloaded.providers.roles.fast, "meta-llama/llama-3-8b:free");
    })
    .await
    .expect("test 1 timed out");
}

#[tokio::test]
async fn contract_sliding_window_language_prompt_and_session_snapshot() {
    timeout(TEST_TIMEOUT, async {
        let dir = TempDir::new().unwrap();
        let paths = init_profile_tree(dir.path()).unwrap();
        let session = SessionStore::open(paths.current_jsonl()).unwrap();

        // Seed 3 turns (6 messages); configure UltraEco or custom window of 2 turns (= 4 messages).
        for i in 1..=3 {
            session
                .append_record(&SessionRecord {
                    id: format!("u_{i}"),
                    ts: Utc::now(),
                    role: SessionRole::User,
                    channel: "tui".to_string(),
                    content: format!("turn-{i}-user"),
                    model: None,
                    tokens_in: 0,
                    tokens_out: 0,
                })
                .unwrap();
            session
                .append_record(&SessionRecord {
                    id: format!("a_{i}"),
                    ts: Utc::now(),
                    role: SessionRole::Assistant,
                    channel: "tui".to_string(),
                    content: format!("turn-{i}-assistant"),
                    model: Some("openrouter/free".to_string()),
                    tokens_in: 2,
                    tokens_out: 2,
                })
                .unwrap();
        }

        let (endpoint, _, bodies) = spawn_chat_mock(200, "Ответ на русском").await;
        let mut cfg = AmadeusConfig::new_default(Language::En, "Kurisu");
        cfg.limits = LimitsConfig {
            preset: LimitsPreset::UltraEco,
            history_window_turns: 2,
            max_response_tokens: 512,
        };
        cfg.providers.offline_fallback_local = false;

        let backend = CoreBackend::with_endpoints(
            paths,
            session,
            cfg,
            SecretsConfig::default(),
            ProviderEndpointConfig {
                openrouter_endpoint: endpoint,
                ..Default::default()
            },
        )
        .unwrap();

        let (tx, mut rx) = mpsc::channel(16);
        backend
            .handle_message(
                "req_chat",
                Channel::Tui,
                "Привет, проверь окно",
                tx,
                CancellationToken::new(),
            )
            .await
            .unwrap();

        let mut done_tokens = None;
        while let Some(ev) = rx.recv().await {
            if let BackendEvent::Done {
                content,
                tokens_in,
                tokens_out,
                ..
            } = ev
            {
                assert_eq!(content, "Ответ на русском");
                done_tokens = Some((tokens_in, tokens_out));
            }
        }
        assert_eq!(done_tokens, Some((11, 4)));

        let sent: serde_json::Value = serde_json::from_str(&bodies.lock().unwrap()[0]).unwrap();
        let msgs = sent["messages"].as_array().unwrap();
        // 1 system + 4 windowed history (turns 2 and 3) + 1 current user = 6 messages
        assert_eq!(msgs.len(), 6);
        assert_eq!(msgs[0]["role"], "system");
        assert!(msgs[0]["content"].as_str().unwrap().contains("Kurisu"));
        assert_eq!(msgs[1]["content"], "turn-2-user");
        assert_eq!(msgs[4]["content"], "turn-3-assistant");
        assert_eq!(msgs[5]["content"], "Привет, проверь окно");

        let snap = backend.snapshot().await;
        assert_eq!(snap.messages.len(), 8);
        assert_eq!(snap.session_tokens_in, 6 + 11);
        assert_eq!(snap.session_tokens_out, 6 + 4);
    })
    .await
    .expect("test 2 timed out");
}

#[tokio::test]
async fn contract_core_offline_returns_localized_error() {
    timeout(TEST_TIMEOUT, async {
        let dir = TempDir::new().unwrap();
        let paths = init_profile_tree(dir.path()).unwrap();
        let session = SessionStore::open(paths.current_jsonl()).unwrap();

        let (endpoint, _, _) = spawn_chat_mock(500, "").await;
        let mut cfg = AmadeusConfig::new_default(Language::Ru, "Amadeus");
        cfg.providers = ProvidersConfig {
            active_profile: "openrouter_free".to_string(),
            custom_endpoint: String::new(),
            offline_fallback_local: false,
            local_endpoint: String::new(),
            local_model: String::new(),
            roles: ProviderRolesConfig::default(),
        };

        let backend = CoreBackend::with_endpoints(
            paths,
            session,
            cfg,
            SecretsConfig::default(),
            ProviderEndpointConfig {
                openrouter_endpoint: endpoint,
                request_timeout: Duration::from_millis(500),
                ..Default::default()
            },
        )
        .unwrap();

        let (tx, _rx) = mpsc::channel(16);
        let err = backend
            .handle_message(
                "req_off",
                Channel::Tui,
                "ping",
                tx,
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            BackendError::ProviderUnavailable(ref msg) if msg == "Нет доступа к ИИ модели"
        ));
    })
    .await
    .expect("test 3 timed out");
}
