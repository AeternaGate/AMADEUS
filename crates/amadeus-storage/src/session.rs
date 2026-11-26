use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::StorageError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionRole {
    User,
    Assistant,
    SystemReset,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRecord {
    pub id: String,
    pub ts: DateTime<Utc>,
    pub role: SessionRole,
    pub channel: String,
    pub content: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub tokens_in: u64,
    #[serde(default)]
    pub tokens_out: u64,
}

#[derive(Debug, Clone)]
pub struct SessionStore {
    path: PathBuf,
    write_lock: Arc<Mutex<()>>,
}

impl SessionStore {
    pub fn open(path: impl Into<PathBuf>) -> Result<Self, StorageError> {
        let path = path.into();
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)?;
        }
        Ok(Self {
            path,
            write_lock: Arc::new(Mutex::new(())),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn append_record(&self, record: &SessionRecord) -> Result<(), StorageError> {
        let line = serde_json::to_string(record)?;
        if let Some(parent) = self.path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)?;
        }

        let _guard = self
            .write_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        let mut needs_leading_newline = false;
        if self.path.exists() {
            let mut raw = Vec::new();
            {
                let mut rf = OpenOptions::new().read(true).open(&self.path)?;
                rf.read_to_end(&mut raw)?;
            }
            if !raw.is_empty() && !raw.ends_with(b"\n") {
                let last_nl = raw.iter().rposition(|&b| b == b'\n');
                let tail_start = last_nl.map_or(0, |idx| idx + 1);
                let tail = &raw[tail_start..];
                if serde_json::from_slice::<SessionRecord>(tail).is_ok() {
                    needs_leading_newline = true;
                } else {
                    // Truncate crash-incomplete trailing line back to last complete newline.
                    let tf = OpenOptions::new().write(true).open(&self.path)?;
                    tf.set_len(tail_start as u64)?;
                    tf.sync_all()?;
                }
            }
        }

        let mut f = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        if needs_leading_newline {
            f.write_all(b"\n")?;
        }
        f.write_all(line.as_bytes())?;
        f.write_all(b"\n")?;
        f.flush()?;
        f.sync_data()?;
        Ok(())
    }

    pub fn append_reset_marker(&self, channel: &str) -> Result<SessionRecord, StorageError> {
        let rec = SessionRecord {
            id: format!("rst_{}", Uuid::new_v4().simple()),
            ts: Utc::now(),
            role: SessionRole::SystemReset,
            channel: channel.to_owned(),
            content: String::new(),
            model: None,
            tokens_in: 0,
            tokens_out: 0,
        };
        self.append_record(&rec)?;
        Ok(rec)
    }

    pub fn flush(&self) -> Result<(), StorageError> {
        let _guard = self
            .write_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if self.path.exists() {
            let mut f = OpenOptions::new().write(true).open(&self.path)?;
            f.flush()?;
            f.sync_all()?;
        }
        Ok(())
    }

    pub fn load_active_session(&self) -> Result<Vec<SessionRecord>, StorageError> {
        if !self.path.exists() {
            return Ok(Vec::new());
        }

        let raw = fs::read_to_string(&self.path)?;
        if raw.trim().is_empty() {
            return Ok(Vec::new());
        }

        let lines: Vec<&str> = raw.split('\n').collect();
        let last_non_empty_idx = lines.iter().rposition(|l| !l.trim().is_empty());

        let mut records = Vec::new();
        for (idx, line) in lines.iter().enumerate() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            match serde_json::from_str::<SessionRecord>(trimmed) {
                Ok(rec) => records.push(rec),
                Err(err) => {
                    if Some(idx) == last_non_empty_idx {
                        tracing::warn!(
                            line = idx + 1,
                            error = %err,
                            "ignoring truncated/corrupt trailing session JSONL line"
                        );
                    } else {
                        return Err(StorageError::CorruptSession {
                            line: idx + 1,
                            detail: err.to_string(),
                        });
                    }
                }
            }
        }

        if let Some(reset_idx) = records
            .iter()
            .rposition(|r| r.role == SessionRole::SystemReset)
        {
            Ok(records.split_off(reset_idx + 1))
        } else {
            Ok(records)
        }
    }
}

pub fn session_token_totals(records: &[SessionRecord]) -> (u64, u64) {
    records.iter().fold((0u64, 0u64), |(acc_in, acc_out), r| {
        (
            acc_in.saturating_add(r.tokens_in),
            acc_out.saturating_add(r.tokens_out),
        )
    })
}
