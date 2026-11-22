use thinkrail_core::{Error, Result, Shell};

/// Executable for an explicitly chosen shell; shells foreign to this platform are rejected.
pub(crate) fn program(shell: Shell) -> Result<&'static str> {
    match shell {
        Shell::Cmd if cfg!(windows) => Ok("cmd.exe"),
        Shell::PowerShell if cfg!(windows) => Ok("powershell.exe"),
        Shell::Pwsh => Ok(if cfg!(windows) { "pwsh.exe" } else { "pwsh" }),
        Shell::Bash if !cfg!(windows) => Ok("/bin/bash"),
        other => Err(Error::invalid(format!(
            "当前平台不支持终端 shell {other:?}，请选择其他 shell"
        ))),
    }
}

/// Launch arguments for `shell`.
pub(crate) fn args(shell: Shell) -> Vec<String> {
    match shell {
        Shell::Cmd => vec!["/D".into()],
        Shell::PowerShell | Shell::Pwsh => vec!["-NoLogo".into(), "-NoProfile".into()],
        Shell::Bash => Vec::new(),
    }
}

/// Environment every ThinkRail shell gets on top of the inherited one.
pub(crate) fn env() -> Vec<(String, String)> {
    vec![
        ("TERM".into(), "xterm-256color".into()),
        ("COLORTERM".into(), "truecolor".into()),
    ]
}
