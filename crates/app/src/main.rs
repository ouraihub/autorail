//! AutoRail Native desktop app: composition root and GPUI views; logging is `autorail-observability`.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod appearance;
mod dialog_keys;
mod panels;
mod services;
mod state;
mod strings;
#[cfg(test)]
mod testing;
mod workbench;

use std::path::PathBuf;

use anyhow::{Context as _, bail};
use autorail_ui::{UiAssets, fonts};
use gpui_kit::{
    AppContext as _, QuitMode, TitlebarOptions, WindowBounds, WindowOptions, component::TitleBar,
    px, size,
};
use tracing::{info, warn};

struct Args {
    data_dir: PathBuf,
    db_path: PathBuf,
}

fn derive_paths(
    data_dir: Option<PathBuf>,
    exe_dir: &std::path::Path,
    user_profile: Option<PathBuf>,
) -> anyhow::Result<(PathBuf, PathBuf)> {
    match data_dir {
        Some(dir) => Ok((dir.clone(), dir.join("autorail.db"))),
        None => {
            let data_dir = user_profile
                .ok_or_else(|| anyhow::anyhow!("找不到用户目录，请用 --data-dir 指定数据目录"))?
                .join(".autorail");
            Ok((data_dir, exe_dir.join("data").join("autorail.db")))
        }
    }
}

/// Database name before the AutoRail rename.
const LEGACY_DB: &str = "thinkrail.db";

/// Renames `thinkrail.db` (and its WAL/SHM side files) next to `db` to `db`'s name, once: only
/// when `db` does not exist yet, so a database created after the rename is never overwritten.
fn migrate_legacy_db(db: &std::path::Path) -> std::io::Result<bool> {
    let Some(dir) = db.parent() else {
        return Ok(false);
    };
    let legacy = dir.join(LEGACY_DB);
    if db.exists() || !legacy.exists() {
        return Ok(false);
    }
    for suffix in ["-wal", "-shm"] {
        let mut from = legacy.clone().into_os_string();
        from.push(suffix);
        let from = PathBuf::from(from);
        if from.exists() {
            let mut to = db.as_os_str().to_owned();
            to.push(suffix);
            std::fs::rename(&from, PathBuf::from(to))?;
        }
    }
    std::fs::rename(&legacy, db)?;
    Ok(true)
}

fn args() -> anyhow::Result<Args> {
    let mut data_dir = None;
    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--data-dir") => {
                data_dir = Some(PathBuf::from(
                    args.next().context("--data-dir 需要一个目录")?,
                ))
            }
            _ => bail!(
                "未知参数：{}（可用：--data-dir <目录>）",
                arg.to_string_lossy()
            ),
        }
    }
    let exe_dir = std::env::current_exe()?
        .parent()
        .map(PathBuf::from)
        .ok_or_else(|| anyhow::anyhow!("找不到程序目录，请用 --data-dir 指定数据目录"))?;
    let user_profile = std::env::var_os("USERPROFILE").map(PathBuf::from);
    let (data_dir, db_path) = derive_paths(data_dir, &exe_dir, user_profile)?;
    Ok(Args { data_dir, db_path })
}

fn main() {
    // An engine launches this same executable as its stdio MCP server; no window, no logging.
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "mcp-host")
    {
        if autorail_host_tools::run_mcp_stdio().is_err() {
            use std::io::Write as _;
            if writeln!(
                std::io::stderr(),
                "AutoRail MCP host failed [MCP_HOST_FAILED]"
            )
            .is_err()
            {
                std::process::exit(3);
            }
            std::process::exit(1);
        }
        return;
    }
    let args = match args() {
        Ok(args) => args,
        Err(_) => fail("启动参数无效，请检查 --data-dir <目录> [STARTUP_ARGUMENTS_INVALID]"),
    };
    let log = match autorail_observability::init(&args.data_dir) {
        Ok(handle) => std::sync::Arc::new(handle),
        Err(_) => fail("日志初始化失败，请检查数据目录权限 [LOG_INIT_FAILED]"),
    };
    info!(version = env!("CARGO_PKG_VERSION"), "app.starting");
    match migrate_legacy_db(&args.db_path) {
        Ok(true) => info!(from = LEGACY_DB, "app.db.migrated"),
        Ok(false) => {}
        Err(_) => fail(
            "无法把旧数据库 thinkrail.db 改名为 autorail.db，请检查数据目录权限 [DB_MIGRATION_FAILED]",
        ),
    }
    let (startup_trace, startup) = autorail_observability::TraceContext::root("app.startup", "app");
    let startup_span = startup.span().clone();
    let built =
        startup_span.in_scope(|| services::build(&args.data_dir, &args.db_path, log.clone()));
    let (services, channels) = match built {
        Ok(built) => built,
        Err(error) => {
            let code = error
                .downcast_ref::<autorail_core::Error>()
                .map(autorail_core::ErrorCode::code)
                .unwrap_or("STARTUP_FAILED");
            startup.fail(code);
            drop(log);
            fail(&format!(
                "应用服务初始化失败 [{code}]，诊断 ID：{}",
                startup_trace.trace_id()
            ))
        }
    };
    let terminals = services.terminals.clone();
    let app_prefs = services.app_prefs.clone();
    let data_dir = args.data_dir.clone();
    gpui_kit::application()
        .with_assets(lumakit_usage_status::UsageStatusAssets(
            lumakit_model_picker::PickerAssets(UiAssets),
        ))
        .with_quit_mode(QuitMode::LastWindowClosed)
        .run(move |cx| {
            let _entered = startup_span.enter();
            gpui_kit::init(cx);
            dialog_keys::init(cx);
            if fonts::register_bundled(cx).is_err() {
                warn!(code = "BUNDLED_FONTS_UNAVAILABLE", "app.fonts.fallback");
            }
            // Before the window opens, so its first frame already has the user's theme (08 A7).
            appearance::AppearanceState::init(app_prefs, &data_dir, cx);
            // The workbench top bar is the title bar (no system caption); the title stays for the
            // taskbar and Alt+Tab.
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::centered(None, size(px(1440.), px(900.)), cx)),
                titlebar: Some(TitlebarOptions {
                    title: Some(strings::shell::WINDOW_TITLE.into()),
                    ..TitleBar::title_bar_options()
                }),
                ..TitleBar::window_options()
            };
            let opened = gpui_kit::open_window(options, cx, move |window, cx| {
                // A system close (title-bar X, Alt+F4, taskbar) must not fall through to
                // DefWindowProc: Windows would destroy the HWND before GPUI drops the window,
                // whose teardown then calls Win32 on a dead handle. Closing the last window quits
                // instead (as `LastWindowClosed` would): GPUI drops windows after its message loop
                // ends, so the hide and its deactivation never reach a removed window.
                window.on_window_should_close(cx, |window, cx| {
                    if cx.windows().len() > 1 {
                        window.remove_window();
                    } else {
                        cx.quit();
                    }
                    false
                });
                cx.new(|cx| workbench::Workbench::new(services, channels, window, cx))
            });
            if opened.is_err() {
                startup.fail("WINDOW_OPEN_FAILED");
                cx.quit();
            } else {
                startup.finish("SUCCESS");
            }
        });
    terminals.shutdown();
    info!("app.exited");
}

/// Reports a failure that happens before logging exists (04 §3 allows stderr only here), then exits.
fn fail(message: &str) -> ! {
    use std::io::Write as _;
    if writeln!(std::io::stderr(), "AutoRail Native 无法启动：{message}").is_err() {
        std::process::exit(3);
    }
    std::process::exit(2)
}
#[cfg(test)]
mod tests {
    use super::{derive_paths, migrate_legacy_db};
    use std::path::PathBuf;

    #[test]
    fn explicit_data_dir_places_database_inside_it() {
        let (data, db) = derive_paths(
            Some(PathBuf::from("C:/data")),
            PathBuf::from("C:/exe").as_path(),
            None,
        )
        .expect("path derivation");
        assert_eq!(data, PathBuf::from("C:/data"));
        assert_eq!(db, PathBuf::from("C:/data/autorail.db"));
    }

    #[test]
    fn default_uses_autorail_and_keeps_database_portable() {
        let (data, db) = derive_paths(
            None,
            PathBuf::from("C:/exe").as_path(),
            Some(PathBuf::from("C:/user")),
        )
        .expect("path derivation");
        assert_eq!(data, PathBuf::from("C:/user/.autorail"));
        assert_eq!(db, PathBuf::from("C:/exe/data/autorail.db"));
    }

    #[test]
    fn legacy_database_and_wal_move_to_the_new_name_once() {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = dir.path().join("autorail.db");
        std::fs::write(dir.path().join("thinkrail.db"), "old").expect("write db");
        std::fs::write(dir.path().join("thinkrail.db-wal"), "wal").expect("write wal");
        assert!(migrate_legacy_db(&db).expect("migrate"));
        assert_eq!(std::fs::read_to_string(&db).expect("read db"), "old");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("autorail.db-wal")).expect("read wal"),
            "wal"
        );
        assert!(!dir.path().join("thinkrail.db").exists());

        // A database created after the rename always wins over a leftover legacy file.
        std::fs::write(dir.path().join("thinkrail.db"), "stale").expect("write stale");
        assert!(!migrate_legacy_db(&db).expect("second run"));
        assert_eq!(std::fs::read_to_string(&db).expect("read db"), "old");
    }
}
