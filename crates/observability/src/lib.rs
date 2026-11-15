//! Logging (native-multi-agent 06): the global subscriber, daily files
//! under `<data>/logs` with Beijing-time stamps, a runtime-switchable
//! level and the bounded tail the log page reads. Lines use LumaKit's
//! grep contract (`TraceId:…|Layer:…|ME:…|EV:…|RT:…`); one user action
//! is one `TraceContext::root`, so `grep "TraceId:<id>"` selects its
//! whole chain.
//!
//! T1.23 moves the subscriber install / panic hook / tail parsing into
//! `lumakit-observability`; this crate now only supplies ThinkRail's
//! filename prefix, filter directive, and the `THINKRAIL_LOG` env
//! override, wrapped in a thin `LogHandle`.

mod tail;

use std::path::{Path, PathBuf};

use anyhow::Context as _;
use lumakit_observability::{DailyLogHandle, LogLevel as LumaLevel};
use thinkrail_core::LogLevel;

pub use lumakit_observability::{OperationGuard, TraceContext, operation};
pub use tail::{LogEntry, tail};

/// File names are `thinkrail-native.YYYY-MM-DD.log` (the appender's UTC date).
pub const FILE_PREFIX: &str = "thinkrail-native";
/// Daily files kept; older ones are deleted at init time.
const KEEP_FILES: usize = 14;
/// Overrides the stored level when set (`EnvFilter` syntax, e.g. `thinkrail_agents=debug`).
const ENV_VAR: &str = "THINKRAIL_LOG";

/// Per-level filter directive (`debug` raises ThinkRail crates and the
/// shared lifecycle events to debug; libraries stay at `info`).
fn filter_directive(level: LumaLevel) -> String {
    match level {
        LumaLevel::Debug | LumaLevel::Trace => {
            "info,thinkrail=debug,lumakit_observability=debug".into()
        }
        LumaLevel::Info => "info".into(),
        LumaLevel::Warn => "warn".into(),
        LumaLevel::Error => "error".into(),
    }
}

fn to_luma(level: LogLevel) -> LumaLevel {
    match level {
        LogLevel::Info => LumaLevel::Info,
        LogLevel::Debug => LumaLevel::Debug,
    }
}

/// The installed logger. Keep it alive until exit; dropping it flushes
/// buffered lines.
pub struct LogHandle {
    inner: DailyLogHandle,
    dir: PathBuf,
    pinned: bool,
}

impl std::fmt::Debug for LogHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LogHandle")
            .field("dir", &self.dir)
            .field("pinned", &self.pinned)
            .finish_non_exhaustive()
    }
}

impl LogHandle {
    /// `<data>/logs`.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Whether `THINKRAIL_LOG` fixes the level, so [`Self::set_level`]
    /// has no effect.
    #[must_use]
    pub fn pinned(&self) -> bool {
        self.pinned
    }

    /// Takes effect immediately, unless the environment variable pins
    /// the level.
    ///
    /// # Errors
    /// Returns `Error` when the filter reload fails.
    pub fn set_level(&self, level: LogLevel) -> anyhow::Result<()> {
        if self.pinned {
            return Ok(());
        }
        self.inner
            .set_level(to_luma(level))
            .context("无法切换日志级别")?;
        tracing::info!(level = level.as_str(), "logging.level.changed");
        Ok(())
    }

    /// The newest `limit` lines of the newest file (see [`tail`]).
    ///
    /// # Errors
    /// Returns an IO error when the newest file cannot be opened or
    /// read.
    pub fn tail(&self, limit: usize) -> std::io::Result<Vec<LogEntry>> {
        tail(&self.dir, limit)
    }
}

/// Installs the global subscriber at `info` (or `THINKRAIL_LOG`); the
/// stored level is applied later with [`LogHandle::set_level`], once
/// the settings database is open. Debug builds also tee to stderr.
///
/// # Errors
/// Returns an error when the log directory cannot be created, the
/// appender fails to open, or a subscriber is already installed.
pub fn init(data_dir: &Path) -> anyhow::Result<LogHandle> {
    let dir = data_dir.join("logs");
    let builder = DailyLogHandle::builder(&dir, FILE_PREFIX)
        .default_level(LumaLevel::Info)
        .keep_days(KEEP_FILES)
        .env_var(ENV_VAR)
        .filter_for(filter_directive)
        .stderr_tee(cfg!(debug_assertions));
    let (inner, pinned) = builder.build().context("无法初始化日志")?;
    Ok(LogHandle { inner, dir, pinned })
}
