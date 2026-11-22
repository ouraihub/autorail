//! PTY lifecycle, tab catalog and replay: implements `TerminalService`. The PTY runtime itself
//! comes from `lumakit-pty`.

mod catalog;
mod runtime;
mod service;
mod shell;
#[cfg(test)]
mod tests;

pub use service::PtyTerminalService;
