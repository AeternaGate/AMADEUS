use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use tracing::Subscriber;
use tracing_subscriber::Layer;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::registry::LookupSpan;
use tracing_subscriber::util::SubscriberInitExt;

use crate::{SecretRegistry, StorageError};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RotatingLogConfig {
    pub max_bytes: u64,
    pub max_files: usize,
}

impl Default for RotatingLogConfig {
    fn default() -> Self {
        Self {
            max_bytes: 5 * 1024 * 1024,
            max_files: 5,
        }
    }
}

struct RotatingFileInner {
    logs_dir: PathBuf,
    config: RotatingLogConfig,
    file: Option<File>,
    current_bytes: u64,
}

impl RotatingFileInner {
    fn new(logs_dir: PathBuf, config: RotatingLogConfig) -> Result<Self, StorageError> {
        fs::create_dir_all(&logs_dir)?;
        let active_path = logs_dir.join("amadeus.log");
        let current_bytes = match fs::metadata(&active_path) {
            Ok(meta) => meta.len(),
            Err(e) if e.kind() == io::ErrorKind::NotFound => 0,
            Err(e) => return Err(StorageError::Io(e)),
        };
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&active_path)?;
        Ok(Self {
            logs_dir,
            config,
            file: Some(file),
            current_bytes,
        })
    }

    fn active_path(&self) -> PathBuf {
        self.logs_dir.join("amadeus.log")
    }

    fn archive_path(&self, idx: usize) -> PathBuf {
        self.logs_dir.join(format!("amadeus.log.{idx}"))
    }

    fn rotate(&mut self) -> io::Result<()> {
        // Drop active handle before renaming (mandatory on Windows).
        if let Some(mut f) = self.file.take() {
            let _ = f.flush();
        }

        let max_files = self.config.max_files.max(1);
        if max_files == 1 {
            let active = self.active_path();
            if active.exists() {
                fs::remove_file(&active)?;
            }
        } else {
            let oldest = self.archive_path(max_files - 1);
            if oldest.exists() {
                fs::remove_file(&oldest)?;
            }

            for idx in (1..max_files - 1).rev() {
                let src = self.archive_path(idx);
                if src.exists() {
                    let dst = self.archive_path(idx + 1);
                    fs::rename(&src, &dst)?;
                }
            }

            let active = self.active_path();
            if active.exists() {
                fs::rename(&active, self.archive_path(1))?;
            }
        }

        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.active_path())?;
        self.file = Some(file);
        self.current_bytes = 0;
        Ok(())
    }

    fn write_all_rotated(&mut self, bytes: &[u8]) -> io::Result<()> {
        if self.config.max_bytes > 0
            && self.current_bytes > 0
            && self.current_bytes.saturating_add(bytes.len() as u64) > self.config.max_bytes
        {
            self.rotate()?;
        }

        if self.file.is_none() {
            let file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(self.active_path())?;
            self.file = Some(file);
        }

        if let Some(f) = self.file.as_mut() {
            f.write_all(bytes)?;
            f.flush()?;
            self.current_bytes = self.current_bytes.saturating_add(bytes.len() as u64);
        }
        Ok(())
    }
}

#[derive(Clone)]
pub struct RedactingLogWriter {
    inner: Arc<Mutex<RotatingFileInner>>,
    registry: SecretRegistry,
}

impl RedactingLogWriter {
    pub fn new(
        logs_dir: &Path,
        registry: SecretRegistry,
        config: RotatingLogConfig,
    ) -> Result<Self, StorageError> {
        let inner = RotatingFileInner::new(logs_dir.to_path_buf(), config)?;
        Ok(Self {
            inner: Arc::new(Mutex::new(inner)),
            registry,
        })
    }
}

pub struct RedactingLogGuard {
    inner: Arc<Mutex<RotatingFileInner>>,
    registry: SecretRegistry,
    buf: Vec<u8>,
}

impl RedactingLogGuard {
    fn flush_buffered(&mut self) -> io::Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        let raw = String::from_utf8_lossy(&self.buf);
        let redacted = self.registry.redact(&raw);
        self.buf.clear();

        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.write_all_rotated(redacted.as_bytes())
    }
}

impl io::Write for RedactingLogGuard {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.buf.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.flush_buffered()
    }
}

impl Drop for RedactingLogGuard {
    fn drop(&mut self) {
        let _ = self.flush_buffered();
    }
}

impl<'a> MakeWriter<'a> for RedactingLogWriter {
    type Writer = RedactingLogGuard;

    fn make_writer(&'a self) -> Self::Writer {
        RedactingLogGuard {
            inner: Arc::clone(&self.inner),
            registry: self.registry.clone(),
            buf: Vec::with_capacity(256),
        }
    }
}

pub fn build_redacting_log_layer<S>(
    logs_dir: &Path,
    registry: SecretRegistry,
    config: RotatingLogConfig,
) -> Result<Box<dyn Layer<S> + Send + Sync>, StorageError>
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    let writer = RedactingLogWriter::new(logs_dir, registry, config)?;
    let layer = tracing_subscriber::fmt::layer()
        .with_writer(writer)
        .with_ansi(false);
    Ok(Box::new(layer))
}

pub fn init_logging(logs_dir: &Path, registry: SecretRegistry) -> Result<(), StorageError> {
    let layer = build_redacting_log_layer(logs_dir, registry, RotatingLogConfig::default())?;
    let env_filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let _ = tracing_subscriber::registry()
        .with(env_filter)
        .with(layer)
        .try_init();
    Ok(())
}
