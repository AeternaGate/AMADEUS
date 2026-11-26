use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use amadeus_ipc::ProviderHealthStatus;
use amadeus_providers::{
    ChatMessage, ModelRoute, OpenAiCompatibleClient, ProviderEndpointConfig, ProviderError,
    ProviderEvent,
};
use amadeus_storage::{Language, ProviderRolesConfig, ProvidersConfig, SecretKeys, SecretsConfig};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

const TEST_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone)]
struct RecordedHttpRequest {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: String,
}

#[derive(Debug, Clone)]
enum MockResponse {
    Sse { status: u16, events: Vec<String> },
    Json { status: u16, body: String },
}

async fn spawn_mock_http_server<F>(handler: F) -> (String, Arc<Mutex<Vec<RecordedHttpRequest>>>)
where
    F: Fn(&RecordedHttpRequest) -> MockResponse + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let recorded_clone = recorded.clone();
    let handler = Arc::new(handler);

    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let recorded = recorded_clone.clone();
            let handler = handler.clone();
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

                let header_str = String::from_utf8_lossy(&buf[..header_end]).to_string();
                let mut lines = header_str.split("\r\n");
                let req_line = lines.next().unwrap_or("");
                let mut parts = req_line.split_whitespace();
                let method = parts.next().unwrap_or("").to_string();
                let path = parts.next().unwrap_or("").to_string();

                let mut headers = HashMap::new();
                let mut content_length: usize = 0;
                for line in lines {
                    if let Some((k, v)) = line.split_once(':') {
                        let key = k.trim().to_ascii_lowercase();
                        let val = v.trim().to_string();
                        if key == "content-length" {
                            content_length = val.parse().unwrap_or(0);
                        }
                        headers.insert(key, val);
                    }
                }

                while buf.len() - header_end < content_length {
                    let n = match stream.read(&mut tmp).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    buf.extend_from_slice(&tmp[..n]);
                }

                let body_bytes = &buf[header_end..buf.len().min(header_end + content_length)];
                let req = RecordedHttpRequest {
                    method,
                    path,
                    headers,
                    body: String::from_utf8_lossy(body_bytes).to_string(),
                };
                recorded.lock().unwrap().push(req.clone());

                match handler(&req) {
                    MockResponse::Sse { status, events } => {
                        let resp_head = format!(
                            "HTTP/1.1 {status} OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n"
                        );
                        let _ = stream.write_all(resp_head.as_bytes()).await;
                        for ev in events {
                            let frame = format!("data: {ev}\n\n");
                            let _ = stream.write_all(frame.as_bytes()).await;
                        }
                        let _ = stream.shutdown().await;
                    }
                    MockResponse::Json { status, body } => {
                        let reason = match status {
                            200 => "OK",
                            429 => "Too Many Requests",
                            500 => "Internal Server Error",
                            _ => "Error",
                        };
                        let resp = format!(
                            "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = stream.write_all(resp.as_bytes()).await;
                        let _ = stream.shutdown().await;
                    }
                }
            });
        }
    });

    (format!("http://127.0.0.1:{}/v1", addr.port()), recorded)
}

#[tokio::test]
async fn contract_sse_streaming_usage_and_openrouter_headers() {
    timeout(TEST_TIMEOUT, async {
        let (endpoint, recorded) = spawn_mock_http_server(|req| {
            if req.method == "GET" && req.path.ends_with("/models") {
                return MockResponse::Json {
                    status: 200,
                    body: r#"{"data":[{"id":"openrouter/free"},{"id":"meta-llama/free"}]}"#
                        .to_string(),
                };
            }
            MockResponse::Sse {
                status: 200,
                events: vec![
                    r#"{"choices":[{"delta":{"content":"Hello "}}]}"#.to_string(),
                    r#"{"choices":[{"delta":{"content":"Kurisu"}}]}"#.to_string(),
                    r#"{"choices":[{"delta":{}}],"usage":{"prompt_tokens":14,"completion_tokens":6}}"#
                        .to_string(),
                    "[DONE]".to_string(),
                ],
            }
        })
        .await;

        let client = OpenAiCompatibleClient::new().unwrap();
        let models = client
            .fetch_models(&endpoint, Some("sk-or-test"), true, Duration::from_secs(1))
            .await
            .unwrap();
        assert_eq!(models, vec!["openrouter/free", "meta-llama/free"]);

        let providers = ProvidersConfig::default();
        let secrets = SecretsConfig {
            keys: SecretKeys {
                openrouter: "sk-or-test".to_string(),
                custom_api: String::new(),
            },
        };
        let endpoints = ProviderEndpointConfig {
            openrouter_endpoint: endpoint.clone(),
            ..Default::default()
        };

        let (tx, mut rx) = mpsc::channel(32);
        let cancel = CancellationToken::new();
        let messages = vec![ChatMessage::user("Hi!")];

        let result = client
            .complete_with_fallback(
                &providers,
                &secrets,
                &endpoints,
                ModelRoute::Fast,
                &messages,
                256,
                Language::En,
                &tx,
                &cancel,
            )
            .await
            .unwrap();
        drop(tx);

        assert_eq!(result.content, "Hello Kurisu");
        assert_eq!(result.tokens_in, 14);
        assert_eq!(result.tokens_out, 6);
        assert_eq!(result.model, "openrouter/free");
        assert!(!result.fallback_used);

        let mut deltas = Vec::new();
        let mut statuses = Vec::new();
        while let Some(ev) = rx.recv().await {
            match ev {
                ProviderEvent::Delta(d) => deltas.push(d),
                ProviderEvent::Status { status, .. } => statuses.push(status),
            }
        }
        assert_eq!(deltas, vec!["Hello ", "Kurisu"]);
        assert!(statuses.contains(&ProviderHealthStatus::Ok));

        let reqs = recorded.lock().unwrap();
        assert_eq!(reqs.len(), 2);
        let chat_req = &reqs[1];
        assert_eq!(chat_req.headers.get("x-title").map(String::as_str), Some("AMADEUS"));
        assert!(chat_req.headers.contains_key("http-referer"));
        assert_eq!(
            chat_req.headers.get("authorization").map(String::as_str),
            Some("Bearer sk-or-test")
        );
    })
    .await
    .expect("test 1 timed out");
}

#[tokio::test]
async fn contract_fallback_on_429_rate_limit() {
    timeout(TEST_TIMEOUT, async {
        let (endpoint, recorded) = spawn_mock_http_server(|req| {
            let body_val: serde_json::Value =
                serde_json::from_str(&req.body).unwrap_or(serde_json::Value::Null);
            let model = body_val["model"].as_str().unwrap_or("");
            if model == "primary/model" {
                MockResponse::Json {
                    status: 429,
                    body: r#"{"error":{"message":"rate limited"}}"#.to_string(),
                }
            } else {
                MockResponse::Sse {
                    status: 200,
                    events: vec![
                        r#"{"choices":[{"delta":{"content":"Recovered"}}],"usage":{"prompt_tokens":5,"completion_tokens":2}}"#.to_string(),
                        "[DONE]".to_string(),
                    ],
                }
            }
        })
        .await;

        let client = OpenAiCompatibleClient::new().unwrap();
        let providers = ProvidersConfig {
            active_profile: "openrouter_free".to_string(),
            custom_endpoint: String::new(),
            offline_fallback_local: false,
            local_endpoint: String::new(),
            local_model: String::new(),
            roles: ProviderRolesConfig {
                fast: "primary/model".to_string(),
                strong: "primary/model".to_string(),
                fallback_chain: vec!["backup/model".to_string()],
            },
        };
        let secrets = SecretsConfig::default();
        let endpoints = ProviderEndpointConfig {
            openrouter_endpoint: endpoint,
            ..Default::default()
        };

        let (tx, mut rx) = mpsc::channel(32);
        let cancel = CancellationToken::new();
        let messages = vec![ChatMessage::user("ping")];

        let result = client
            .complete_with_fallback(
                &providers,
                &secrets,
                &endpoints,
                ModelRoute::Fast,
                &messages,
                128,
                Language::Ru,
                &tx,
                &cancel,
            )
            .await
            .unwrap();
        drop(tx);

        assert_eq!(result.content, "Recovered");
        assert_eq!(result.model, "backup/model");
        assert!(result.fallback_used);

        let mut statuses = Vec::new();
        while let Some(ev) = rx.recv().await {
            if let ProviderEvent::Status { status, .. } = ev {
                statuses.push(status);
            }
        }
        assert!(statuses.contains(&ProviderHealthStatus::RateLimited));
        assert!(statuses.contains(&ProviderHealthStatus::Fallback));

        let reqs = recorded.lock().unwrap();
        assert_eq!(reqs.len(), 2);
    })
    .await
    .expect("test 2 timed out");
}

#[tokio::test]
async fn contract_local_offline_fallback_and_localized_unavailable_errors() {
    timeout(TEST_TIMEOUT, async {
        let (dead_cloud_endpoint, _) = spawn_mock_http_server(|_| MockResponse::Json {
            status: 503,
            body: r#"{"error":"unavailable"}"#.to_string(),
        })
        .await;

        let (local_endpoint, local_reqs) = spawn_mock_http_server(|req| {
            if req.method == "GET" && req.path.ends_with("/models") {
                return MockResponse::Json {
                    status: 200,
                    body: r#"{"data":[{"id":"qwen2.5:7b"}]}"#.to_string(),
                };
            }
            MockResponse::Sse {
                status: 200,
                events: vec![
                    r#"{"choices":[{"delta":{"content":"Local reply"}}],"usage":{"prompt_tokens":3,"completion_tokens":2}}"#.to_string(),
                    "[DONE]".to_string(),
                ],
            }
        })
        .await;

        let client = OpenAiCompatibleClient::new().unwrap();
        let providers_local_ok = ProvidersConfig {
            active_profile: "openrouter_free".to_string(),
            custom_endpoint: String::new(),
            offline_fallback_local: true,
            local_endpoint: local_endpoint.clone(),
            local_model: String::new(),
            roles: ProviderRolesConfig::default(),
        };
        let endpoints = ProviderEndpointConfig {
            openrouter_endpoint: dead_cloud_endpoint.clone(),
            local_probe_timeout: Duration::from_millis(500),
            request_timeout: Duration::from_millis(500),
            ..Default::default()
        };

        let (tx1, _rx1) = mpsc::channel(16);
        let res_local = client
            .complete_with_fallback(
                &providers_local_ok,
                &SecretsConfig::default(),
                &endpoints,
                ModelRoute::Fast,
                &[ChatMessage::user("hello")],
                128,
                Language::Ru,
                &tx1,
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(res_local.content, "Local reply");
        assert_eq!(res_local.provider, "local");
        assert_eq!(res_local.model, "qwen2.5:7b");
        assert!(res_local.fallback_used);
        assert_eq!(local_reqs.lock().unwrap().len(), 2);

        // Now point local endpoint to an unused/closed loopback port -> full offline error.
        let closed_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let closed_port = closed_listener.local_addr().unwrap().port();
        drop(closed_listener);

        let providers_all_dead = ProvidersConfig {
            active_profile: "openrouter_free".to_string(),
            custom_endpoint: String::new(),
            offline_fallback_local: true,
            local_endpoint: format!("http://127.0.0.1:{closed_port}/v1"),
            local_model: String::new(),
            roles: ProviderRolesConfig::default(),
        };

        let (tx2, mut rx2) = mpsc::channel(16);
        let err_ru = client
            .complete_with_fallback(
                &providers_all_dead,
                &SecretsConfig::default(),
                &endpoints,
                ModelRoute::Fast,
                &[ChatMessage::user("привет")],
                128,
                Language::Ru,
                &tx2,
                &CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(
            err_ru,
            ProviderError::AllProvidersUnavailable(ref m) if m == "Нет доступа к ИИ модели"
        ));

        let mut saw_offline = false;
        while let Ok(ev) = rx2.try_recv() {
            if matches!(
                ev,
                ProviderEvent::Status {
                    status: ProviderHealthStatus::Offline,
                    ..
                }
            ) {
                saw_offline = true;
            }
        }
        assert!(saw_offline);

        let (tx3, _rx3) = mpsc::channel(16);
        let err_en = client
            .complete_with_fallback(
                &providers_all_dead,
                &SecretsConfig::default(),
                &endpoints,
                ModelRoute::Fast,
                &[ChatMessage::user("hello")],
                128,
                Language::En,
                &tx3,
                &CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(
            err_en,
            ProviderError::AllProvidersUnavailable(ref m) if m == "No AI model available"
        ));
    })
    .await
    .expect("test 3 timed out");
}

#[tokio::test]
async fn contract_custom_profile_uses_providers_custom_endpoint_and_key() {
    timeout(TEST_TIMEOUT, async {
        let (custom_endpoint, recorded) = spawn_mock_http_server(|_| MockResponse::Sse {
            status: 200,
            events: vec![
                r#"{"choices":[{"delta":{"content":"Custom OK"}}],"usage":{"prompt_tokens":4,"completion_tokens":2}}"#.to_string(),
                "[DONE]".to_string(),
            ],
        })
        .await;

        let client = OpenAiCompatibleClient::new().unwrap();
        let providers = ProvidersConfig {
            active_profile: "custom".to_string(),
            custom_endpoint,
            offline_fallback_local: false,
            local_endpoint: String::new(),
            local_model: String::new(),
            roles: ProviderRolesConfig {
                fast: "custom-model-v1".to_string(),
                strong: "custom-model-v1".to_string(),
                fallback_chain: vec![],
            },
        };
        let secrets = SecretsConfig {
            keys: SecretKeys {
                openrouter: String::new(),
                custom_api: "sk-custom-token-42".to_string(),
            },
        };

        let (tx, _rx) = mpsc::channel(8);
        let res = client
            .complete_with_fallback(
                &providers,
                &secrets,
                &ProviderEndpointConfig::default(),
                ModelRoute::Fast,
                &[ChatMessage::user("hi")],
                64,
                Language::En,
                &tx,
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(res.content, "Custom OK");
        assert_eq!(res.provider, "custom");

        let reqs = recorded.lock().unwrap();
        assert_eq!(reqs.len(), 1);
        assert_eq!(
            reqs[0].headers.get("authorization").map(String::as_str),
            Some("Bearer sk-custom-token-42")
        );
        assert!(!reqs[0].headers.contains_key("http-referer"));
    })
    .await
    .expect("custom endpoint test timed out");
}
