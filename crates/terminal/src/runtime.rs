//! One live shell: the PTY, its threads and exit handling come from `lumakit-pty`; this layer
//! keeps ThinkRail's replay history with contiguous byte offsets, the size it reports on attach,
//! and the `TerminalEvent` publishing the panel consumes.

use std::{
    path::Path,
    sync::{Arc, mpsc::Receiver},
    thread::{self, JoinHandle},
};

use lumakit_pty::{PtyRuntime, RuntimeError, RuntimeEvent, SpawnOptions, TermSize};
use parking_lot::Mutex;
use thinkrail_core::{
    Attached, Error, ErrorKind, GridSize, Result, Shell, TerminalEvent, TerminalRuntimeId,
    TerminalSink, WorkspaceId,
};
use tracing::{info, warn};

use crate::shell;

const HISTORY_BYTES: usize = 131_072;
const MAX_INPUT: usize = 65_536;

#[derive(Debug, Default)]
struct History {
    text: String,
    truncated: bool,
    end: u64,
}

impl History {
    /// Assigns the chunk's byte offset and appends it in one step, keeping the newest 128 KiB.
    fn append(&mut self, data: &str) -> u64 {
        let offset = self.end;
        self.end += data.len() as u64;
        self.text.push_str(data);
        if self.text.len() > HISTORY_BYTES {
            let mut cut = self.text.len() - HISTORY_BYTES;
            while !self.text.is_char_boundary(cut) {
                cut += 1;
            }
            self.text.drain(..cut);
            self.truncated = true;
        }
        offset
    }
}

/// One live shell behind a PTY, with the publisher thread that forwards its output.
pub(crate) struct Runtime {
    pub(crate) id: TerminalRuntimeId,
    pub(crate) workspace: WorkspaceId,
    pub(crate) tab_key: String,
    pty: PtyRuntime,
    history: Arc<Mutex<History>>,
    size: Mutex<GridSize>,
    publisher: Mutex<Option<JoinHandle<()>>>,
}

pub(crate) struct SpawnRequest<'a> {
    pub workspace: WorkspaceId,
    pub tab_key: String,
    pub shell: Shell,
    pub size: GridSize,
    pub cwd: &'a Path,
    pub sink: Arc<dyn TerminalSink>,
}

pub(crate) fn validate_size(size: GridSize) -> Result<()> {
    if size.cols == 0 || size.rows == 0 || size.cols > 32_767 || size.rows > 32_767 {
        return Err(Error::invalid("终端尺寸须为 1..32767"));
    }
    Ok(())
}

fn term_size(size: GridSize) -> TermSize {
    TermSize {
        cols: size.cols,
        rows: size.rows,
    }
}

/// The worktree as a shell expects it: Windows verbatim prefixes (`\\?\`) stripped, else shells
/// show and inherit the provider-qualified path.
fn plain_path(path: &Path) -> std::path::PathBuf {
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}").into()
    } else if let Some(rest) = text.strip_prefix(r"\\?\") {
        rest.into()
    } else {
        path.to_path_buf()
    }
}

fn closed() -> Error {
    Error::new(ErrorKind::SessionClosed, "终端已退出，请重新连接")
}

/// Maps a `lumakit-pty` failure to the domain error; the message stays generic because the
/// underlying text can carry paths.
fn pty_error(what: &str, error: RuntimeError) -> Error {
    match error {
        RuntimeError::Closed => closed(),
        RuntimeError::InvalidSize(_, _) => Error::invalid("终端尺寸须为 1..32767"),
        RuntimeError::ExitTimeout(_) => Error::timeout("终端进程未在 5 秒内退出"),
        _ => Error::external(what),
    }
}

impl Runtime {
    pub(crate) fn spawn(request: SpawnRequest<'_>) -> Result<Self> {
        validate_size(request.size)?;
        let program = shell::program(request.shell)?;
        let pty = PtyRuntime::spawn(SpawnOptions {
            program: program.into(),
            args: shell::args(request.shell),
            cwd: plain_path(request.cwd),
            size: term_size(request.size),
            encoding: "utf-8".into(),
            env: shell::env(),
            ..SpawnOptions::default()
        })
        .map_err(|error| pty_error("无法启动终端 shell", error))?;
        let events = pty
            .take_events()
            .ok_or_else(|| Error::external("无法读取终端"))?;
        let id = TerminalRuntimeId::generate();
        let history = Arc::new(Mutex::new(History::default()));
        let publisher = {
            let id = id.clone();
            let history = history.clone();
            let sink = request.sink;
            let span = tracing::Span::current();
            thread::Builder::new()
                .name("thinkrail-terminal-publisher".into())
                .spawn(move || span.in_scope(|| publish(&events, &id, &history, sink.as_ref())))
                .map_err(|_| Error::external("无法读取终端"))?
        };
        info!(runtime = %id, workspace = %request.workspace, shell = ?request.shell, "terminal.runtime.started");
        Ok(Self {
            id,
            workspace: request.workspace,
            tab_key: request.tab_key,
            pty,
            history,
            size: Mutex::new(request.size),
            publisher: Mutex::new(Some(publisher)),
        })
    }

    pub(crate) fn is_exited(&self) -> bool {
        self.pty.is_exited()
    }

    /// Replay and its end offset come from the same lock the publisher assigns offsets under.
    pub(crate) fn attached(&self, created: bool) -> Attached {
        let history = self.history.lock();
        Attached {
            runtime: self.id.clone(),
            created,
            replay: history.text.clone(),
            replay_truncated: history.truncated,
            replay_end_offset: history.end,
            size: *self.size.lock(),
        }
    }

    pub(crate) fn write(&self, data: &str) -> Result<()> {
        if data.len() > MAX_INPUT {
            return Err(Error::invalid("终端输入超过 64 KiB"));
        }
        self.pty
            .write(data.as_bytes())
            .map_err(|error| pty_error("终端写入失败", error))
    }

    pub(crate) fn resize(&self, size: GridSize) -> Result<()> {
        validate_size(size)?;
        let mut current = self.size.lock();
        if *current == size {
            return Ok(());
        }
        self.pty
            .resize(term_size(size))
            .map_err(|error| pty_error("终端调整尺寸失败", error))?;
        *current = size;
        Ok(())
    }

    /// Ends the shell and joins the PTY threads. Success means the process was observed to exit.
    /// The publisher is detached when the sink is blocked: a stalled sink must not stall
    /// shutdown, and it stops once the PTY's queue is dropped.
    pub(crate) fn shutdown(&self) -> Result<()> {
        self.pty
            .shutdown()
            .map_err(|error| pty_error("无法结束终端进程", error))?;
        if self.pty.exit_code().is_none() {
            return Err(Error::external("无法确认终端进程退出状态"));
        }
        if let Some(handle) = self.publisher.lock().take()
            && handle.is_finished()
            && let Err(payload) = handle.join()
        {
            std::panic::resume_unwind(payload);
        }
        Ok(())
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        if let Err(error) = self.shutdown() {
            warn!(runtime = %self.id, code = %thinkrail_core::ErrorCode::code(&error), "terminal.runtime.drop_cleanup_failed");
        }
    }
}

/// Forwards PTY output in order. Offsets are assigned under the history lock so a concurrent
/// attach sees a replay whose end offset matches the next published chunk.
fn publish(
    events: &Receiver<RuntimeEvent>,
    id: &TerminalRuntimeId,
    history: &Mutex<History>,
    sink: &dyn TerminalSink,
) {
    for event in events {
        match event {
            RuntimeEvent::Data { text, .. } => {
                if text.is_empty() {
                    continue;
                }
                let byte_offset = history.lock().append(&text);
                sink.publish(TerminalEvent::Data {
                    runtime: id.clone(),
                    byte_offset,
                    data: text,
                });
            }
            RuntimeEvent::Exited { exit_code } => {
                let exit_code = exit_code.and_then(|code| u32::try_from(code).ok());
                info!(runtime = %id, exit_code = ?exit_code, "terminal.runtime.exited");
                sink.publish(TerminalEvent::Exit {
                    runtime: id.clone(),
                    exit_code,
                });
                return;
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_offsets_are_contiguous_and_trim_on_char_boundaries() {
        let mut history = History::default();
        assert_eq!(history.append("ab"), 0);
        assert_eq!(history.append("中"), 2);
        let big = "中".repeat(HISTORY_BYTES / 3 + 10);
        assert_eq!(history.append(&big), 5);
        assert!(history.truncated);
        assert!(history.text.len() <= HISTORY_BYTES);
        assert!(history.text.chars().all(|c| c == '中'));
        assert_eq!(history.end, 5 + big.len() as u64);
    }
}
