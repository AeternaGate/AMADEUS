use std::collections::VecDeque;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use amadeus_ipc::{
    Channel, ChatDeltaPayload, ChatDonePayload, DaemonLock, IpcEnvelope, IpcEvent,
    ProviderStatusPayload, SystemErrorPayload, SystemPongPayload, SystemRestartingPayload,
    generate_ephemeral_token,
};
use amadeus_storage::{
    ProfilePaths, SecretRegistry, acquire_start_lock, atomic_write_restricted, init_profile_tree,
    is_pid_alive,
};
use futures_util::{SinkExt, StreamExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, broadcast, mpsc, watch};
use tokio::task::{JoinHandle, JoinSet};
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_util::sync::CancellationToken;

use crate::auth::accept_authenticated_ws;
use crate::{BackendError, BackendEvent, DaemonError, DialogueBackend};

pub type RestartHook = Arc<dyn Fn(&Path, u32) -> Result<(), DaemonError> + Send + Sync>;

const BROADCAST_CAPACITY: usize = 512;
const MAX_QUEUED_CHATS: usize = 64;
const CLIENT_DIRECT_CAPACITY: usize = 64;
const BACKEND_EVENT_CAPACITY: usize = 128;
const RESTART_CLIENT_DRAIN_TIMEOUT: Duration = Duration::from_millis(500);
const SHUTDOWN_CLIENT_DRAIN_TIMEOUT: Duration = Duration::from_millis(200);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShutdownReason {
    SignalOrRequested,
    Restart,
}

#[derive(Clone)]
pub struct DaemonConfig {
    pub home: PathBuf,
    pub secret_registry: SecretRegistry,
    pub restart_hook: Option<RestartHook>,
    pub reload_secrets_hook: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl DaemonConfig {
    pub fn new(home: impl Into<PathBuf>, secret_registry: SecretRegistry) -> Self {
        Self {
            home: home.into(),
            secret_registry,
            restart_hook: None,
            reload_secrets_hook: None,
        }
    }
}

#[derive(Clone)]
pub struct ShutdownTrigger {
    shutdown_tx: watch::Sender<bool>,
}

impl ShutdownTrigger {
    pub fn request_shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
    }
}

pub struct DaemonHandle {
    addr: SocketAddr,
    lock: DaemonLock,
    lock_path: PathBuf,
    shutdown_tx: watch::Sender<bool>,
    join_handle: JoinHandle<Result<ShutdownReason, DaemonError>>,
}

impl DaemonHandle {
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn port(&self) -> u16 {
        self.lock.port
    }

    pub fn token(&self) -> &str {
        &self.lock.token
    }

    pub fn lock_path(&self) -> &Path {
        &self.lock_path
    }

    pub fn daemon_lock(&self) -> &DaemonLock {
        &self.lock
    }

    pub fn shutdown_trigger(&self) -> ShutdownTrigger {
        ShutdownTrigger {
            shutdown_tx: self.shutdown_tx.clone(),
        }
    }

    pub fn request_shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
    }

    pub async fn wait(self) -> Result<ShutdownReason, DaemonError> {
        self.join_handle
            .await
            .map_err(|e| DaemonError::RestartFailed(format!("daemon task join failed: {e}")))?
    }

    pub async fn shutdown(self) -> Result<ShutdownReason, DaemonError> {
        self.request_shutdown();
        self.wait().await
    }
}

struct QueuedChat {
    request_id: String,
    channel: Channel,
    text: String,
    cancel: CancellationToken,
}

#[derive(Default)]
struct QueueState {
    active: Option<(String, CancellationToken)>,
    pending: VecDeque<QueuedChat>,
}

struct ChatQueue {
    state: Mutex<QueueState>,
    notify: Notify,
}

enum EnqueueStatus {
    Queued,
    Full,
}

impl ChatQueue {
    fn new() -> Self {
        Self {
            state: Mutex::new(QueueState::default()),
            notify: Notify::new(),
        }
    }

    fn enqueue(&self, request_id: String, channel: Channel, text: String) -> EnqueueStatus {
        let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if guard.pending.len() >= MAX_QUEUED_CHATS {
            return EnqueueStatus::Full;
        }
        guard.pending.push_back(QueuedChat {
            request_id,
            channel,
            text,
            cancel: CancellationToken::new(),
        });
        drop(guard);
        self.notify.notify_one();
        EnqueueStatus::Queued
    }

    fn cancel(&self, target_request_id: Option<&str>) {
        let guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        match target_request_id {
            None => {
                if let Some((_, tok)) = &guard.active {
                    tok.cancel();
                } else if let Some(front) = guard.pending.front() {
                    front.cancel.cancel();
                }
            }
            Some(target_id) => {
                if let Some((active_id, tok)) = &guard.active
                    && active_id == target_id
                {
                    tok.cancel();
                    return;
                }
                for item in &guard.pending {
                    if item.request_id == target_id {
                        item.cancel.cancel();
                        break;
                    }
                }
            }
        }
    }

    fn cancel_all(&self) {
        let guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if let Some((_, tok)) = &guard.active {
            tok.cancel();
        }
        for item in &guard.pending {
            item.cancel.cancel();
        }
    }

    fn pop_next_or_clear_active(&self) -> Option<QueuedChat> {
        let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        guard.active = None;
        if let Some(job) = guard.pending.pop_front() {
            if !job.cancel.is_cancelled() {
                guard.active = Some((job.request_id.clone(), job.cancel.clone()));
            }
            Some(job)
        } else {
            None
        }
    }

    fn clear_active(&self) {
        let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        guard.active = None;
    }
}

struct SharedState {
    backend: Arc<dyn DialogueBackend>,
    broadcast_tx: broadcast::Sender<IpcEnvelope>,
    queue: Arc<ChatQueue>,
    restart_triggered: AtomicBool,
    restart_tx: mpsc::Sender<String>,
    reload_secrets_hook: Option<Arc<dyn Fn() + Send + Sync>>,
    token: String,
    pid: u32,
}

pub struct DaemonServer;

impl DaemonServer {
    pub async fn start(
        config: DaemonConfig,
        backend: Arc<dyn DialogueBackend>,
    ) -> Result<DaemonHandle, DaemonError> {
        let paths = init_profile_tree(&config.home)?;
        let start_lock_path = paths.daemon_start_lock();
        let _start_guard =
            tokio::task::spawn_blocking(move || acquire_start_lock(&start_lock_path))
                .await
                .map_err(|e| {
                    DaemonError::StartLockFailed(PathBuf::from(format!(
                        "start lock task panicked: {e}"
                    )))
                })??;

        let lock_path = paths.daemon_lock();
        if lock_path.exists() {
            match std::fs::read_to_string(&lock_path) {
                Ok(raw) => match DaemonLock::from_json_str(&raw) {
                    Ok(existing) => {
                        if is_pid_alive(existing.pid) {
                            return Err(DaemonError::AlreadyRunning {
                                pid: existing.pid,
                                port: existing.port,
                            });
                        }
                        tracing::warn!(
                            stale_pid = existing.pid,
                            "replacing stale daemon.lock for dead process"
                        );
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, "replacing corrupt daemon.lock");
                    }
                },
                Err(err) => {
                    tracing::warn!(error = %err, "failed reading existing daemon.lock; replacing");
                }
            }
        }

        let token = generate_ephemeral_token()?;
        config.secret_registry.register(&token);

        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let pid = std::process::id();
        let lock = DaemonLock::new(pid, addr.port(), token.clone())?;
        let lock_json = lock.to_json_pretty()?;
        atomic_write_restricted(&lock_path, lock_json.as_bytes())?;

        drop(_start_guard);

        tracing::info!(port = addr.port(), pid, "amadeus-daemon listening");

        let (broadcast_tx, _) = broadcast::channel::<IpcEnvelope>(BROADCAST_CAPACITY);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let (restart_tx, restart_rx) = mpsc::channel::<String>(1);
        let queue = Arc::new(ChatQueue::new());

        let state = Arc::new(SharedState {
            backend,
            broadcast_tx,
            queue,
            restart_triggered: AtomicBool::new(false),
            restart_tx,
            reload_secrets_hook: config.reload_secrets_hook.clone(),
            token: token.clone(),
            pid,
        });

        let join_handle = tokio::spawn(run_daemon_loop(
            listener,
            paths,
            config,
            lock.clone(),
            state,
            shutdown_rx,
            restart_rx,
        ));

        Ok(DaemonHandle {
            addr,
            lock,
            lock_path,
            shutdown_tx,
            join_handle,
        })
    }
}

async fn run_daemon_loop(
    listener: TcpListener,
    paths: ProfilePaths,
    config: DaemonConfig,
    own_lock: DaemonLock,
    state: Arc<SharedState>,
    mut shutdown_rx: watch::Receiver<bool>,
    mut restart_rx: mpsc::Receiver<String>,
) -> Result<ShutdownReason, DaemonError> {
    let queue_stop = CancellationToken::new();
    let clients_stop = CancellationToken::new();
    let worker_handle = tokio::spawn(run_queue_worker(state.clone(), queue_stop.clone()));
    let mut client_tasks: JoinSet<()> = JoinSet::new();

    let mut restart_request_id: Option<String> = None;

    loop {
        if *shutdown_rx.borrow() {
            break;
        }
        tokio::select! {
            accept_res = listener.accept() => {
                match accept_res {
                    Ok((stream, _peer)) => {
                        let st = state.clone();
                        let stop = clients_stop.clone();
                        client_tasks.spawn(async move {
                            handle_tcp_connection(stream, st, stop).await;
                        });
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, "TCP accept error");
                    }
                }
            }
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    break;
                }
            }
            maybe_req_id = restart_rx.recv() => {
                if let Some(req_id) = maybe_req_id {
                    restart_request_id = Some(req_id);
                    break;
                }
            }
            Some(_) = client_tasks.join_next(), if !client_tasks.is_empty() => {}
        }
    }

    drop(listener);

    if let Some(req_id) = restart_request_id {
        if let Ok(env) = IpcEnvelope::new(
            req_id,
            Channel::System,
            &IpcEvent::SystemRestarting(SystemRestartingPayload {
                reason: "system.restart requested".to_string(),
            }),
        ) {
            let _ = state.broadcast_tx.send(env);
        }

        // Allow active client writer loops to flush `system.restarting` and send WS Close.
        let _ = tokio::time::timeout(RESTART_CLIENT_DRAIN_TIMEOUT, async {
            while client_tasks.join_next().await.is_some() {}
        })
        .await;
        clients_stop.cancel();
        let _ = tokio::time::timeout(Duration::from_millis(100), async {
            while client_tasks.join_next().await.is_some() {}
        })
        .await;

        state.queue.cancel_all();
        queue_stop.cancel();
        state.queue.notify.notify_waiters();
        let _ = tokio::time::timeout(Duration::from_millis(500), worker_handle).await;

        if let Err(err) = state.backend.flush().await {
            tracing::error!(error = %err, "failed to flush session store during restart");
        }

        remove_own_daemon_lock(&paths, &own_lock).await;

        if let Some(hook) = &config.restart_hook {
            hook(&config.home, own_lock.pid)?;
        } else {
            spawn_detached_daemon(&config.home)?;
        }

        Ok(ShutdownReason::Restart)
    } else {
        clients_stop.cancel();
        let _ = tokio::time::timeout(SHUTDOWN_CLIENT_DRAIN_TIMEOUT, async {
            while client_tasks.join_next().await.is_some() {}
        })
        .await;

        state.queue.cancel_all();
        queue_stop.cancel();
        state.queue.notify.notify_waiters();
        let _ = tokio::time::timeout(Duration::from_millis(500), worker_handle).await;

        if let Err(err) = state.backend.flush().await {
            tracing::error!(error = %err, "failed to flush session store during shutdown");
        }

        remove_own_daemon_lock(&paths, &own_lock).await;

        Ok(ShutdownReason::SignalOrRequested)
    }
}

async fn remove_own_daemon_lock(paths: &ProfilePaths, own_lock: &DaemonLock) {
    let start_lock_path = paths.daemon_start_lock();
    let lock_path = paths.daemon_lock();
    let expected_pid = own_lock.pid;
    let expected_token = own_lock.token.clone();

    let _ = tokio::task::spawn_blocking(move || {
        let _guard = acquire_start_lock(&start_lock_path).ok();
        if let Ok(raw) = std::fs::read_to_string(&lock_path)
            && let Ok(disk_lock) = DaemonLock::from_json_str(&raw)
            && disk_lock.pid == expected_pid
            && disk_lock.token == expected_token
        {
            let _ = std::fs::remove_file(&lock_path);
        }
    })
    .await;
}

pub fn spawn_detached_daemon(home: &Path) -> Result<(), DaemonError> {
    let exe = std::env::current_exe()?;
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("--home")
        .arg(home)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: pre_exec runs in the child between fork and exec;
        // libc::setsid() is async-signal-safe and creates a new session.
        unsafe {
            cmd.pre_exec(|| {
                if unsafe { libc::setsid() } == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }

    cmd.spawn()
        .map(|_child| ())
        .map_err(|e| DaemonError::RestartFailed(e.to_string()))
}

async fn run_queue_worker(state: Arc<SharedState>, stop: CancellationToken) {
    loop {
        let job = loop {
            if stop.is_cancelled() {
                return;
            }
            if let Some(job) = state.queue.pop_next_or_clear_active() {
                break job;
            }
            tokio::select! {
                _ = state.queue.notify.notified() => {}
                _ = stop.cancelled() => return,
            }
        };

        if job.cancel.is_cancelled() {
            broadcast_system_error(
                &state.broadcast_tx,
                &job.request_id,
                job.channel,
                "cancelled",
                "request cancelled before execution",
            );
            state.queue.clear_active();
            continue;
        }

        let (ev_tx, mut ev_rx) = mpsc::channel::<BackendEvent>(BACKEND_EVENT_CAPACITY);
        let broadcast_tx = state.broadcast_tx.clone();
        let req_id = job.request_id.clone();
        let ch = job.channel;

        let forward_task = tokio::spawn(async move {
            while let Some(ev) = ev_rx.recv().await {
                let ipc_event = match ev {
                    BackendEvent::Delta(delta) => IpcEvent::ChatDelta(ChatDeltaPayload {
                        request_id: req_id.clone(),
                        delta,
                    }),
                    BackendEvent::Done {
                        content,
                        tokens_in,
                        tokens_out,
                        model,
                        fallback_used,
                    } => IpcEvent::ChatDone(ChatDonePayload {
                        request_id: req_id.clone(),
                        content,
                        tokens_in,
                        tokens_out,
                        model,
                        fallback_used,
                    }),
                    BackendEvent::ProviderStatus {
                        status,
                        provider,
                        model,
                        detail,
                    } => IpcEvent::ProviderStatus(ProviderStatusPayload {
                        status,
                        provider,
                        model,
                        detail,
                    }),
                };
                if let Ok(env) = IpcEnvelope::new(req_id.clone(), ch, &ipc_event) {
                    let _ = broadcast_tx.send(env);
                }
            }
        });

        let result = state
            .backend
            .handle_message(
                &job.request_id,
                job.channel,
                &job.text,
                ev_tx,
                job.cancel.clone(),
            )
            .await;

        let _ = forward_task.await;
        state.queue.clear_active();

        match result {
            Ok(()) => {}
            Err(BackendError::Cancelled) => {
                broadcast_system_error(
                    &state.broadcast_tx,
                    &job.request_id,
                    job.channel,
                    "cancelled",
                    "generation cancelled",
                );
            }
            Err(err) => {
                broadcast_system_error(
                    &state.broadcast_tx,
                    &job.request_id,
                    job.channel,
                    "backend_error",
                    &err.to_string(),
                );
            }
        }
    }
}

fn broadcast_system_error(
    broadcast_tx: &broadcast::Sender<IpcEnvelope>,
    request_id: &str,
    channel: Channel,
    code: &str,
    message: &str,
) {
    if let Ok(env) = IpcEnvelope::new(
        request_id,
        channel,
        &IpcEvent::SystemError(SystemErrorPayload {
            code: code.to_owned(),
            message: message.to_owned(),
        }),
    ) {
        let _ = broadcast_tx.send(env);
    }
}

async fn send_direct_error(
    tx: &mpsc::Sender<WsMessage>,
    request_id: &str,
    channel: Channel,
    code: &str,
    message: &str,
) {
    if let Ok(env) = IpcEnvelope::new(
        request_id,
        channel,
        &IpcEvent::SystemError(SystemErrorPayload {
            code: code.to_owned(),
            message: message.to_owned(),
        }),
    ) && let Ok(json) = env.to_json_string()
    {
        let _ = tx.send(WsMessage::Text(json.into())).await;
    }
}

async fn handle_tcp_connection(
    stream: TcpStream,
    state: Arc<SharedState>,
    clients_stop: CancellationToken,
) {
    let ws = match accept_authenticated_ws(stream, state.token.clone()).await {
        Ok(ws) => ws,
        Err(err) => {
            tracing::debug!(error = %err, "rejected WebSocket upgrade");
            return;
        }
    };

    // Subscribe BEFORE snapshotting so no live broadcast frames can be missed.
    let mut broadcast_rx = state.broadcast_tx.subscribe();
    let snapshot = state.backend.snapshot().await;
    let snapshot_env = match IpcEnvelope::new(
        "snapshot",
        Channel::System,
        &IpcEvent::SessionSnapshot(snapshot),
    ) {
        Ok(env) => env,
        Err(err) => {
            tracing::error!(error = %err, "failed to construct session.snapshot envelope");
            return;
        }
    };
    let snapshot_json = match snapshot_env.to_json_string() {
        Ok(j) => j,
        Err(err) => {
            tracing::error!(error = %err, "failed to serialize session.snapshot");
            return;
        }
    };

    let (mut ws_sink, mut ws_stream) = ws.split();
    if ws_sink
        .send(WsMessage::Text(snapshot_json.into()))
        .await
        .is_err()
    {
        return;
    }

    let (direct_tx, mut direct_rx) = mpsc::channel::<WsMessage>(CLIENT_DIRECT_CAPACITY);
    let reader_stop = clients_stop.clone();

    let writer_task = tokio::spawn(async move {
        loop {
            tokio::select! {
                biased;
                maybe_msg = direct_rx.recv() => {
                    match maybe_msg {
                        Some(msg) => {
                            if ws_sink.send(msg).await.is_err() {
                                break;
                            }
                        }
                        None => break,
                    }
                }
                bcast = broadcast_rx.recv() => {
                    match bcast {
                        Ok(env) => {
                            let is_restarting = env.event_type == "system.restarting";
                            if let Ok(json) = env.to_json_string() {
                                if ws_sink.send(WsMessage::Text(json.into())).await.is_err() {
                                    break;
                                }
                                if is_restarting {
                                    let _ = ws_sink.send(WsMessage::Close(None)).await;
                                    break;
                                }
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(skipped)) => {
                            tracing::warn!(skipped, "client lagged on broadcast channel");
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
                _ = clients_stop.cancelled() => {
                    let _ = ws_sink.send(WsMessage::Close(None)).await;
                    break;
                }
            }
        }
    });

    loop {
        let next_frame = tokio::select! {
            _ = reader_stop.cancelled() => break,
            frame = ws_stream.next() => frame,
        };
        let Some(frame_res) = next_frame else {
            break;
        };
        let msg = match frame_res {
            Ok(m) => m,
            Err(_) => break,
        };

        match msg {
            WsMessage::Text(text) => {
                process_client_text(&text, &state, &direct_tx).await;
            }
            WsMessage::Close(_) => break,
            WsMessage::Ping(payload) => {
                let _ = direct_tx.send(WsMessage::Pong(payload)).await;
            }
            WsMessage::Pong(_) => {}
            WsMessage::Binary(_) | WsMessage::Frame(_) => {
                send_direct_error(
                    &direct_tx,
                    "invalid_frame",
                    Channel::System,
                    "invalid_frame",
                    "binary WebSocket frames are not supported in IPC v1",
                )
                .await;
            }
        }
    }

    drop(direct_tx);
    let _ = writer_task.await;
}

async fn process_client_text(
    raw: &str,
    state: &Arc<SharedState>,
    direct_tx: &mpsc::Sender<WsMessage>,
) {
    let env = match IpcEnvelope::from_json_str(raw) {
        Ok(env) => env,
        Err(err) => {
            send_direct_error(
                direct_tx,
                "invalid_frame",
                Channel::System,
                "invalid_frame",
                &err.to_string(),
            )
            .await;
            return;
        }
    };

    if !env.channel.is_stage1_active() {
        send_direct_error(
            direct_tx,
            &env.request_id,
            Channel::System,
            "unsupported_channel",
            &format!(
                "channel '{}' is not active in Stage 1",
                env.channel.as_str()
            ),
        )
        .await;
        return;
    }

    let event = match env.decode_event() {
        Ok(ev) => ev,
        Err(err) => {
            send_direct_error(
                direct_tx,
                &env.request_id,
                env.channel,
                "invalid_event",
                &err.to_string(),
            )
            .await;
            return;
        }
    };

    match event {
        IpcEvent::SystemPing(_) => {
            if let Ok(resp) = IpcEnvelope::new(
                env.request_id,
                Channel::System,
                &IpcEvent::SystemPong(SystemPongPayload {
                    pid: state.pid,
                    version: env!("CARGO_PKG_VERSION").to_string(),
                }),
            ) && let Ok(json) = resp.to_json_string()
            {
                let _ = direct_tx.send(WsMessage::Text(json.into())).await;
            }
        }
        IpcEvent::ChatSend(payload) => {
            match state
                .queue
                .enqueue(env.request_id.clone(), env.channel, payload.text)
            {
                EnqueueStatus::Queued => {}
                EnqueueStatus::Full => {
                    send_direct_error(
                        direct_tx,
                        &env.request_id,
                        env.channel,
                        "queue_full",
                        "generation queue is full",
                    )
                    .await;
                }
            }
        }
        IpcEvent::ChatCancel(payload) => {
            state.queue.cancel(payload.target_request_id.as_deref());
        }
        IpcEvent::SessionReset(_) => {
            state.queue.cancel_all();
            match state.backend.reset_session().await {
                Ok(()) => {
                    let snapshot = state.backend.snapshot().await;
                    if let Ok(snap_env) = IpcEnvelope::new(
                        env.request_id,
                        Channel::System,
                        &IpcEvent::SessionSnapshot(snapshot),
                    ) {
                        let _ = state.broadcast_tx.send(snap_env);
                    }
                }
                Err(err) => {
                    send_direct_error(
                        direct_tx,
                        &env.request_id,
                        env.channel,
                        "reset_failed",
                        &err.to_string(),
                    )
                    .await;
                }
            }
        }
        IpcEvent::ConfigReload(_) => {
            if let Err(err) = state.backend.reload_config().await {
                send_direct_error(
                    direct_tx,
                    &env.request_id,
                    env.channel,
                    "reload_failed",
                    &err.to_string(),
                )
                .await;
            } else if let Some(hook) = &state.reload_secrets_hook {
                hook();
            }
        }
        IpcEvent::SystemRestart(_) => {
            if !state.restart_triggered.swap(true, Ordering::SeqCst) {
                let _ = state.restart_tx.send(env.request_id).await;
            }
        }
        IpcEvent::SystemPong(_)
        | IpcEvent::SystemRestarting(_)
        | IpcEvent::SystemError(_)
        | IpcEvent::ChatDelta(_)
        | IpcEvent::ChatDone(_)
        | IpcEvent::ProviderStatus(_)
        | IpcEvent::SessionSnapshot(_) => {
            send_direct_error(
                direct_tx,
                &env.request_id,
                env.channel,
                "invalid_client_event",
                &format!("event '{}' is server-to-client only", event.event_type()),
            )
            .await;
        }
    }
}
