use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use amadeus_ipc::DaemonLock;
use amadeus_storage::{ProfilePaths, acquire_start_lock, is_pid_alive};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use crate::TuiError;

pub const RECONNECT_BACKOFF_MS: [u64; 5] = [50, 100, 200, 350, 500];

pub fn daemon_exe_name() -> &'static str {
    if cfg!(windows) {
        "amadeus-daemon.exe"
    } else {
        "amadeus-daemon"
    }
}

pub fn find_daemon_binary() -> PathBuf {
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let sibling = dir.join(daemon_exe_name());
        if sibling.exists() {
            return sibling;
        }
    }
    PathBuf::from(daemon_exe_name())
}

pub fn spawn_detached_daemon(daemon_bin: &Path, home: &Path) -> Result<(), TuiError> {
    let mut cmd = Command::new(daemon_bin);
    cmd.arg("--home")
        .arg(home)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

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
        cmd.process_group(0);
    }

    cmd.spawn()
        .map(|_child| ())
        .map_err(|e| TuiError::DaemonStart(daemon_bin.to_path_buf(), e.to_string()))
}

pub fn try_read_live_daemon_lock(paths: &ProfilePaths) -> Option<DaemonLock> {
    let raw = fs::read_to_string(paths.daemon_lock()).ok()?;
    let lock = DaemonLock::from_json_str(&raw).ok()?;
    if is_pid_alive(lock.pid) {
        Some(lock)
    } else {
        None
    }
}

pub async fn ensure_daemon_running(home: &Path) -> Result<DaemonLock, TuiError> {
    let paths = ProfilePaths::new(home);
    let start_lock_path = paths.daemon_start_lock();
    let _guard = tokio::task::spawn_blocking(move || acquire_start_lock(&start_lock_path))
        .await
        .map_err(|e| TuiError::DaemonStart(paths.daemon_start_lock(), e.to_string()))??;

    if let Some(lock) = try_read_live_daemon_lock(&paths) {
        return Ok(lock);
    }

    let daemon_bin = find_daemon_binary();
    spawn_detached_daemon(&daemon_bin, home)?;

    for attempt in 0..20 {
        if let Some(lock) = try_read_live_daemon_lock(&paths) {
            return Ok(lock);
        }
        let delay = RECONNECT_BACKOFF_MS[attempt.min(RECONNECT_BACKOFF_MS.len() - 1)];
        tokio::time::sleep(Duration::from_millis(delay)).await;
    }

    Err(TuiError::DaemonWaitTimeout(paths.daemon_lock()))
}

pub fn build_ws_request(lock: &DaemonLock) -> Result<http::Request<()>, TuiError> {
    let mut req = format!("ws://127.0.0.1:{}/", lock.port).into_client_request()?;
    let auth_val: http::HeaderValue = format!("Bearer {}", lock.token)
        .parse()
        .map_err(|_| TuiError::DaemonWaitTimeout(PathBuf::from("invalid token header")))?;
    req.headers_mut()
        .insert(http::header::AUTHORIZATION, auth_val);
    Ok(req)
}

pub async fn connect_daemon_ws(
    lock: &DaemonLock,
) -> Result<WebSocketStream<MaybeTlsStream<TcpStream>>, TuiError> {
    let req = build_ws_request(lock)?;
    let (ws, _) = tokio_tungstenite::connect_async(req).await?;
    Ok(ws)
}
