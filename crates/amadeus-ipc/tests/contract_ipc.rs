use amadeus_ipc::{
    AuthReject, Channel, ChatCancelPayload, ChatDonePayload, ChatSendPayload, DaemonLock,
    IPC_PROTOCOL_VERSION, IpcEnvelope, IpcEvent, MessageRole, ProviderHealthStatus,
    ProviderStatusPayload, SessionSnapshotMessage, SessionSnapshotPayload, SystemPingPayload,
    generate_ephemeral_token, is_valid_hex_token, validate_upgrade_headers,
};
use chrono::Utc;

#[test]
fn ipc_auth_token_origin_and_bearer_contract() {
    let t1 = generate_ephemeral_token().expect("CSPRNG token 1 should succeed");
    let t2 = generate_ephemeral_token().expect("CSPRNG token 2 should succeed");

    assert_eq!(t1.len(), 64);
    assert!(is_valid_hex_token(&t1));
    assert!(t1.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
    assert_ne!(t1, t2);

    // Valid Bearer without Origin
    assert_eq!(
        validate_upgrade_headers(None, Some(&format!("Bearer {t1}")), &t1),
        Ok(())
    );
    // RFC 9110 case-insensitive scheme
    assert_eq!(
        validate_upgrade_headers(None, Some(&format!("bearer {t1}")), &t1),
        Ok(())
    );

    // Origin header present -> 403 Forbidden (even with valid Bearer or empty Origin)
    assert_eq!(
        validate_upgrade_headers(
            Some("https://evil.example"),
            Some(&format!("Bearer {t1}")),
            &t1,
        ),
        Err(AuthReject::Forbidden403)
    );
    assert_eq!(
        validate_upgrade_headers(Some(""), Some(&format!("Bearer {t1}")), &t1),
        Err(AuthReject::Forbidden403)
    );

    // Unauthorized cases -> 401 Unauthorized
    assert_eq!(
        validate_upgrade_headers(None, None, &t1),
        Err(AuthReject::Unauthorized401)
    );
    assert_eq!(
        validate_upgrade_headers(None, Some(&format!("Basic {t1}")), &t1),
        Err(AuthReject::Unauthorized401)
    );
    assert_eq!(
        validate_upgrade_headers(None, Some(&format!("Bearer{t1}")), &t1),
        Err(AuthReject::Unauthorized401)
    );
    assert_eq!(
        validate_upgrade_headers(None, Some(&format!("Bearer  {t1}")), &t1),
        Err(AuthReject::Unauthorized401)
    );
    assert_eq!(
        validate_upgrade_headers(None, Some("Bearer "), &t1),
        Err(AuthReject::Unauthorized401)
    );

    let mut flipped = t1.clone();
    let last = if flipped.ends_with('0') { '1' } else { '0' };
    flipped.pop();
    flipped.push(last);
    assert_eq!(
        validate_upgrade_headers(None, Some(&format!("Bearer {flipped}")), &t1),
        Err(AuthReject::Unauthorized401)
    );

    let truncated = &t1[..63];
    assert_eq!(
        validate_upgrade_headers(None, Some(&format!("Bearer {truncated}")), &t1),
        Err(AuthReject::Unauthorized401)
    );

    let longer = format!("{t1}a");
    assert_eq!(
        validate_upgrade_headers(None, Some(&format!("Bearer {longer}")), &t1),
        Err(AuthReject::Unauthorized401)
    );

    let upper = t1.to_ascii_uppercase();
    assert_eq!(
        validate_upgrade_headers(None, Some(&format!("Bearer {upper}")), &t1),
        Err(AuthReject::Unauthorized401)
    );

    // Fail-closed when expected_token is empty or invalid
    assert_eq!(
        validate_upgrade_headers(None, Some("Bearer "), ""),
        Err(AuthReject::Unauthorized401)
    );
    assert_eq!(
        validate_upgrade_headers(None, Some(&format!("Bearer {t1}")), ""),
        Err(AuthReject::Unauthorized401)
    );
}

#[test]
fn ipc_envelope_v1_events_and_daemon_lock_contract() {
    let events = vec![
        (
            "req_ping",
            Channel::System,
            IpcEvent::SystemPing(SystemPingPayload {}),
        ),
        (
            "req_send",
            Channel::Tui,
            IpcEvent::ChatSend(ChatSendPayload {
                text: "Привет".to_string(),
            }),
        ),
        (
            "req_cancel",
            Channel::Tui,
            IpcEvent::ChatCancel(ChatCancelPayload {
                target_request_id: Some("req_send".to_string()),
            }),
        ),
        (
            "req_done",
            Channel::Tui,
            IpcEvent::ChatDone(ChatDonePayload {
                request_id: "req_send".to_string(),
                content: "Ответ".to_string(),
                tokens_in: 10,
                tokens_out: 4,
                model: "openrouter/free".to_string(),
                fallback_used: false,
            }),
        ),
        (
            "req_status",
            Channel::System,
            IpcEvent::ProviderStatus(ProviderStatusPayload {
                status: ProviderHealthStatus::RateLimited,
                provider: "openrouter".to_string(),
                model: "openrouter/free".to_string(),
                detail: Some("429".to_string()),
            }),
        ),
        (
            "req_snap",
            Channel::System,
            IpcEvent::SessionSnapshot(SessionSnapshotPayload {
                messages: vec![SessionSnapshotMessage {
                    id: "msg_1".to_string(),
                    ts: Utc::now(),
                    role: MessageRole::User,
                    channel: Channel::Tui,
                    content: "hi".to_string(),
                    model: None,
                    tokens_in: 0,
                    tokens_out: 0,
                }],
                session_tokens_in: 10,
                session_tokens_out: 4,
                active_model: "openrouter/free".to_string(),
                active_provider: "openrouter".to_string(),
            }),
        ),
    ];

    for (req_id, channel, event) in events {
        let env = IpcEnvelope::new(req_id, channel, &event).expect("envelope creation");
        assert_eq!(env.v, IPC_PROTOCOL_VERSION);
        let raw = env.to_json_string().expect("serialize");
        let parsed = IpcEnvelope::from_json_str(&raw).expect("deserialize");
        let decoded = parsed.decode_event().expect("decode");
        assert_eq!(decoded, event);
    }

    // Channel Stage 1 active vs reserved Stage 3/5 variants
    assert!(Channel::Tui.is_stage1_active());
    assert!(Channel::System.is_stage1_active());
    assert!(!Channel::Voice.is_stage1_active());
    assert!(!Channel::MinecraftOwner.is_stage1_active());
    assert!(!Channel::MinecraftGuest.is_stage1_active());

    assert_eq!(
        serde_json::from_str::<Channel>(r#""voice""#).unwrap(),
        Channel::Voice
    );
    assert_eq!(
        serde_json::from_str::<Channel>(r#""minecraft:owner""#).unwrap(),
        Channel::MinecraftOwner
    );
    assert_eq!(
        serde_json::from_str::<Channel>(r#""minecraft:guest""#).unwrap(),
        Channel::MinecraftGuest
    );
    assert!(serde_json::from_str::<Channel>(r#""discord""#).is_err());

    // Unsupported version & unknown event_type rejected
    let v2_json = r#"{"v":2,"request_id":"r1","channel":"tui","event_type":"system.ping","payload":{},"timestamp":"2026-11-26T08:00:00Z"}"#;
    assert!(IpcEnvelope::from_json_str(v2_json).is_err());
    let v0_json = r#"{"v":0,"request_id":"r1","channel":"tui","event_type":"system.ping","payload":{},"timestamp":"2026-11-26T08:00:00Z"}"#;
    assert!(IpcEnvelope::from_json_str(v0_json).is_err());

    let unknown_ev = r#"{"v":1,"request_id":"r1","channel":"tui","event_type":"future.event","payload":{},"timestamp":"2026-11-26T08:00:00Z"}"#;
    let parsed_unknown = IpcEnvelope::from_json_str(unknown_ev).expect("valid v1 envelope");
    assert!(parsed_unknown.decode_event().is_err());

    // DaemonLock round-trip and validation
    let tok = generate_ephemeral_token().unwrap();
    let lock = DaemonLock::new(12345, 54321, tok.clone()).expect("valid daemon lock");
    assert_eq!(lock.v, 1);
    let lock_json = lock.to_json_pretty().expect("serialize daemon lock");
    let lock_roundtrip = DaemonLock::from_json_str(&lock_json).expect("parse daemon lock");
    assert_eq!(lock_roundtrip, lock);

    assert!(DaemonLock::new(0, 54321, tok.clone()).is_err());
    assert!(DaemonLock::new(12345, 0, tok).is_err());
    assert!(DaemonLock::new(12345, 54321, "not_hex".to_string()).is_err());
    assert!(
        DaemonLock::from_json_str(
            r#"{"pid":12345,"port":54321,"token":"0000000000000000000000000000000000000000000000000000000000000000","v":2}"#
        )
        .is_err()
    );
}
