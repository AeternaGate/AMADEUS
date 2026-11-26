use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use directories::BaseDirs;

use crate::{StorageError, atomic_write};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HomeSource {
    CliFlag,
    EnvVar,
    PointerFile,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HomeResolution {
    Resolved { path: PathBuf, source: HomeSource },
    NeedsWizard { suggested_default: PathBuf },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallMode {
    Portable,
    System,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfilePaths {
    pub root: PathBuf,
}

impl ProfilePaths {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn bin_dir(&self) -> PathBuf {
        self.root.join("bin")
    }

    pub fn config_dir(&self) -> PathBuf {
        self.root.join("config")
    }

    pub fn amadeus_toml(&self) -> PathBuf {
        self.config_dir().join("amadeus.toml")
    }

    pub fn secrets_toml(&self) -> PathBuf {
        self.config_dir().join("secrets.toml")
    }

    pub fn runtime_dir(&self) -> PathBuf {
        self.root.join("runtime")
    }

    pub fn daemon_lock(&self) -> PathBuf {
        self.runtime_dir().join("daemon.lock")
    }

    pub fn daemon_start_lock(&self) -> PathBuf {
        self.runtime_dir().join("daemon.start.lock")
    }

    pub fn memory_dir(&self) -> PathBuf {
        self.root.join("memory")
    }

    pub fn session_dir(&self) -> PathBuf {
        self.memory_dir().join("session")
    }

    pub fn current_jsonl(&self) -> PathBuf {
        self.session_dir().join("current.jsonl")
    }

    pub fn memory_self_dir(&self) -> PathBuf {
        self.memory_dir().join("self")
    }

    pub fn memory_user_dir(&self) -> PathBuf {
        self.memory_dir().join("user")
    }

    pub fn memory_projects_dir(&self) -> PathBuf {
        self.memory_dir().join("projects")
    }

    pub fn memory_knowledge_dir(&self) -> PathBuf {
        self.memory_dir().join("knowledge")
    }

    pub fn avatars_dir(&self) -> PathBuf {
        self.root.join("avatars")
    }

    pub fn models_dir(&self) -> PathBuf {
        self.root.join("models")
    }

    pub fn backups_dir(&self) -> PathBuf {
        self.root.join("backups")
    }

    pub fn logs_dir(&self) -> PathBuf {
        self.root.join("logs")
    }

    pub fn amadeus_log(&self) -> PathBuf {
        self.logs_dir().join("amadeus.log")
    }

    pub fn agents_md(&self) -> PathBuf {
        self.root.join("AGENTS.md")
    }
}

fn absolutize(raw: &Path) -> Result<PathBuf, StorageError> {
    if raw.as_os_str().is_empty() {
        return Err(StorageError::InvalidPath("path is empty".to_string()));
    }
    if raw.is_absolute() {
        Ok(raw.to_path_buf())
    } else {
        Ok(std::env::current_dir()?.join(raw))
    }
}

pub fn default_pointer_file_path() -> Result<PathBuf, StorageError> {
    let base = BaseDirs::new().ok_or_else(|| {
        StorageError::InvalidPath("unable to determine OS config directory".to_string())
    })?;
    Ok(base.config_dir().join("amadeus").join("home.path"))
}

pub fn default_suggested_home() -> Result<PathBuf, StorageError> {
    let base = BaseDirs::new().ok_or_else(|| {
        StorageError::InvalidPath("unable to determine OS home/local data directory".to_string())
    })?;
    #[cfg(windows)]
    {
        Ok(base.data_local_dir().join("amadeus-home"))
    }
    #[cfg(not(windows))]
    {
        Ok(base.home_dir().join("amadeus-home"))
    }
}

pub fn resolve_amadeus_home(cli_home: Option<&Path>) -> Result<HomeResolution, StorageError> {
    let env_home = std::env::var("AMADEUS_HOME").ok();
    let pointer_file = default_pointer_file_path()?;
    let suggested = default_suggested_home()?;
    resolve_amadeus_home_with(
        cli_home,
        env_home.as_deref(),
        Some(&pointer_file),
        &suggested,
    )
}

pub fn resolve_amadeus_home_with(
    cli_home: Option<&Path>,
    env_home: Option<&str>,
    pointer_file: Option<&Path>,
    suggested_default: &Path,
) -> Result<HomeResolution, StorageError> {
    if let Some(cli) = cli_home {
        let trimmed = cli.to_string_lossy();
        if !trimmed.trim().is_empty() {
            return Ok(HomeResolution::Resolved {
                path: absolutize(cli)?,
                source: HomeSource::CliFlag,
            });
        }
    }

    if let Some(env_val) = env_home {
        let trimmed = env_val.trim();
        if !trimmed.is_empty() {
            return Ok(HomeResolution::Resolved {
                path: absolutize(Path::new(trimmed))?,
                source: HomeSource::EnvVar,
            });
        }
    }

    if let Some(pf) = pointer_file
        && pf.is_file()
    {
        let raw = fs::read_to_string(pf)?;
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return Ok(HomeResolution::Resolved {
                path: absolutize(Path::new(trimmed))?,
                source: HomeSource::PointerFile,
            });
        }
    }

    Ok(HomeResolution::NeedsWizard {
        suggested_default: suggested_default.to_path_buf(),
    })
}

pub fn save_home_path(home: &Path) -> Result<PathBuf, StorageError> {
    let pointer_file = default_pointer_file_path()?;
    save_home_path_to(&pointer_file, home)?;
    Ok(pointer_file)
}

pub fn save_home_path_to(pointer_file: &Path, home: &Path) -> Result<(), StorageError> {
    let abs = absolutize(home)?;
    let line = format!("{}\n", abs.display());
    atomic_write(pointer_file, line.as_bytes())
}

pub fn check_home_writable(home: &Path) -> Result<(), StorageError> {
    fs::create_dir_all(home)?;
    let probe = home.join(format!(".amadeus_write_check.tmp.{}", std::process::id()));
    {
        let mut f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&probe)?;
        f.write_all(b"ok")?;
        f.sync_all()?;
    }
    let _ = fs::remove_file(&probe);
    Ok(())
}

const RUNTIME_AGENTS_MD: &str = "\
# AMADEUS Profile Workspace Rules (`AGENTS.md`)

This directory (`amadeus-home/`) stores AMADEUS runtime profile data, configuration, logs, and session history.

- NEVER read, copy, or expose `config/secrets.toml` or `runtime/daemon.lock` in prompts, logs, or external tool outputs.
- Keep `config/amadeus.toml` valid TOML matching `schema_version = 1`.
- Treat `memory/session/current.jsonl` as append-only JSONL.
";

pub fn init_profile_tree(home: &Path) -> Result<ProfilePaths, StorageError> {
    let paths = ProfilePaths::new(home);
    let dirs = [
        paths.bin_dir(),
        paths.config_dir(),
        paths.runtime_dir(),
        paths.memory_dir(),
        paths.session_dir(),
        paths.memory_self_dir(),
        paths.memory_user_dir(),
        paths.memory_projects_dir(),
        paths.memory_knowledge_dir(),
        paths.avatars_dir(),
        paths.models_dir(),
        paths.backups_dir(),
        paths.logs_dir(),
    ];

    for dir in dirs {
        fs::create_dir_all(dir)?;
    }

    let agents_path = paths.agents_md();
    if !agents_path.exists() {
        atomic_write(&agents_path, RUNTIME_AGENTS_MD.as_bytes())?;
    }

    Ok(paths)
}

pub fn detect_install_mode(home: &Path, current_exe: Option<&Path>) -> InstallMode {
    let paths = ProfilePaths::new(home);
    let bin_dir = paths.bin_dir();
    let expected_bin = bin_dir.join(if cfg!(windows) {
        "amadeus.exe"
    } else {
        "amadeus"
    });

    if !expected_bin.is_file() {
        return InstallMode::System;
    }

    let Some(exe) = current_exe else {
        return InstallMode::System;
    };
    let Some(exe_parent) = exe.parent() else {
        return InstallMode::System;
    };

    let same_dir = match (fs::canonicalize(exe_parent), fs::canonicalize(&bin_dir)) {
        (Ok(a), Ok(b)) => a == b,
        _ => exe_parent == bin_dir,
    };

    if same_dir {
        InstallMode::Portable
    } else {
        InstallMode::System
    }
}
