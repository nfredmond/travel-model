//! Desktop app for Travel Model.
//!
//! The window has four screens ("Pick a region", "Review the data found",
//! "Run the model", and "Results") and an "About" page with the parity
//! ledger. Every screen talks to the Rust side through
//! `api::AppState::dispatch`. A run is `tm_run::run`, the same call the
//! `travel-model` command line makes; it needs the model pack, which the
//! installers carry as a resource (see `api::runs::find_pack`).
//!
//! Command-line flags:
//!
//! - `--self-test` builds the app exactly as a normal start does
//!   (configuration, embedded front end, ledger, command handlers, event
//!   loop) but opens no window. It prints one line of JSON to stdout and
//!   exits 0, or prints a JSON error to stderr and exits 1. See README.md
//!   for how to read its output from a release build, which is a Windows
//!   GUI-subsystem program.
//! - `--serve` is browser mode: no window; the same front end and commands
//!   are served on `http://127.0.0.1:<port>/?session=<key>` and the default
//!   browser is opened there. `--port <n>` picks the port (default: any free
//!   port) and `--no-browser` skips opening the browser. The address, with
//!   its per-run session key, is printed to stdout and written to
//!   `<state dir>/browser-mode.json`. If another copy of the app holds the
//!   state folder (see `instance.rs`), it prints a JSON error to stderr and
//!   exits 3.

// Release builds use the GUI subsystem so no console window opens beside the app.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod api;
mod instance;
mod ledger;
mod server;

use std::io::Write;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use serde::Serialize;
use tauri::Manager;

/// `docs/parity-ledger.md` as it was at build time, or "" if it was missing.
const LEDGER_MARKDOWN: &str = include_str!(concat!(env!("OUT_DIR"), "/parity-ledger.md"));
/// License notices of the npm packages bundled into the front end, written by
/// `scripts/third-party-notices.mjs` and embedded by `build.rs` ("" if the
/// file was missing at build time). The About screen shows it.
const THIRD_PARTY_NOTICES: &str =
    include_str!(concat!(env!("OUT_DIR"), "/third-party-notices.txt"));
const MAIN_WINDOW: &str = "main";
/// Browser mode's address, in the state folder.
const BROWSER_MODE_FILE: &str = "browser-mode.json";

/// The one command the window calls. `cmd` names an `api` command and
/// `args` is its JSON argument object. Runs off the main thread. When
/// another copy holds the data folder, every command is refused with the
/// message in [`instance::Busy`]. A command that panics is turned into an
/// error, so the window gets a rejected promise instead of waiting forever.
#[tauri::command(async)]
fn api(
    app: tauri::AppHandle,
    cmd: String,
    args: Option<serde_json::Value>,
) -> Result<serde_json::Value, String> {
    let Some(state) = app.try_state::<Arc<api::AppState>>() else {
        return Err(match app.try_state::<instance::Busy>() {
            Some(busy) => busy.0.clone(),
            None => "The app has not finished starting. Try again in a moment.".into(),
        });
    };
    let args = args.unwrap_or_else(|| serde_json::json!({}));
    catch_unwind(AssertUnwindSafe(|| state.dispatch(&cmd, &args)))
        .unwrap_or_else(|p| Err(server::panic_error(&cmd, p.as_ref())))
}

/// Gives the window its app state if this copy can lock the data folder.
/// Otherwise the window still opens, but [`api`] refuses every command and
/// the folder is left untouched. If the lock file cannot be made at all
/// (for example, a read-only folder), the app runs without the lock rather
/// than not at all.
fn manage_unless_busy(app: &tauri::App, state: Arc<api::AppState>) {
    match instance::acquire(&state.paths.state_dir) {
        Ok(lock) => {
            // No server runs for this folder now, so an address left by an
            // earlier browser-mode run is stale.
            let _ = std::fs::remove_file(state.paths.state_dir.join(BROWSER_MODE_FILE));
            app.manage(lock);
            app.manage(state);
        }
        Err(instance::LockError::Held) => {
            app.manage(instance::Busy(instance::busy_message(
                &state.paths.state_dir,
            )));
        }
        Err(instance::LockError::Io(e)) => {
            eprintln!(
                "{}",
                serde_json::json!({ "warning": format!("cannot lock the data folder: {e}") })
            );
            app.manage(state);
        }
    }
}

#[derive(Serialize)]
struct SelfTestReport<'a> {
    name: &'a str,
    version: String,
    identifier: &'a str,
    ledger_embedded: bool,
    ledger_comparisons: usize,
    ledger_sha256: String,
    model_build: &'static str,
}

fn app_state(app: &tauri::App, mode: &str) -> Result<Arc<api::AppState>, String> {
    let info = app.package_info();
    let default_dir = app
        .path()
        .app_local_data_dir()
        .map_err(|e| format!("cannot find the app's data folder: {e}"))?;
    let build = api::BuildInfo {
        name: info.name.clone(),
        version: info.version.to_string(),
        identifier: app.config().identifier.clone(),
        ledger: ledger::parse(LEDGER_MARKDOWN),
        third_party_notices: THIRD_PARTY_NOTICES.to_string(),
    };
    let mut paths = api::Paths::resolve(&default_dir);
    paths.pack_dir = api::runs::find_pack(app.path().resource_dir().ok().as_deref());
    Ok(Arc::new(api::AppState::new(build, mode, paths)))
}

/// Build the app. The main window is declared in tauri.conf.json with
/// `"create": false`, so it opens only when `open_window` is true.
fn build_app(open_window: bool) -> tauri::Result<tauri::App> {
    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![api])
        .setup(move |app| {
            // Runs when the event loop starts, so only for the window. Browser
            // mode never starts the event loop and manages its state in `serve`.
            if open_window {
                let state = app_state(app, "desktop")?;
                manage_unless_busy(app, state);
                let config = app
                    .config()
                    .app
                    .windows
                    .iter()
                    .find(|w| w.label == MAIN_WINDOW)
                    .ok_or("tauri.conf.json declares no window labeled \"main\"")?
                    .clone();
                tauri::WebviewWindowBuilder::from_config(app.handle(), &config)?.build()?;
            }
            Ok(())
        })
        .build(tauri::generate_context!())
}

fn self_test() -> i32 {
    let app = match build_app(false) {
        Ok(app) => app,
        Err(e) => {
            let error = serde_json::json!({ "self_test": "failed", "error": e.to_string() });
            eprintln!("{error}");
            return 1;
        }
    };
    let info = app.package_info();
    let ledger = ledger::parse(LEDGER_MARKDOWN);
    let report = SelfTestReport {
        name: &info.name,
        version: info.version.to_string(),
        identifier: &app.config().identifier,
        ledger_embedded: ledger.embedded,
        ledger_comparisons: ledger.comparisons,
        ledger_sha256: tm_data::sha256::sha256_hex(LEDGER_MARKDOWN.as_bytes()),
        model_build: tm_run::BUILD_ID,
    };
    let line = serde_json::to_string(&report).expect("self-test report serializes");
    let mut out = std::io::stdout().lock();
    match writeln!(out, "{line}").and_then(|()| out.flush()) {
        Ok(()) => 0,
        Err(_) => 1,
    }
}

/// The app's embedded front end, read through Tauri's asset resolver (in a
/// development build it reads `dist/` from disk). Wrap it in
/// [`server::KnownAssets`] with [`known_assets`]: for a path it does not
/// have, the embedded resolver answers with `index.html`.
struct TauriAssets(tauri::AssetResolver<tauri::Wry>);

/// The embedded front end's file paths, without the leading slash. Empty in
/// a development build, which embeds nothing.
fn known_assets(resolver: &tauri::AssetResolver<tauri::Wry>) -> Vec<String> {
    resolver
        .iter()
        .map(|(key, _)| key.trim_start_matches('/').to_string())
        .collect()
}

impl server::AssetSource for TauriAssets {
    fn asset(&self, path: &str) -> Option<(Vec<u8>, String)> {
        let a = self.0.get(path.to_string())?;
        let mime = if a.mime_type.is_empty() {
            server::mime_for(path).to_string()
        } else {
            a.mime_type
        };
        Some((a.bytes, mime))
    }
}

struct StateCommands(Arc<api::AppState>);

impl server::Commands for StateCommands {
    fn call(&self, cmd: &str, args: &serde_json::Value) -> Result<serde_json::Value, String> {
        self.0.dispatch(cmd, args)
    }
}

fn serve(args: &[String]) -> i32 {
    let port = match args.iter().position(|a| a == "--port") {
        Some(i) => match args.get(i + 1).and_then(|p| p.parse::<u16>().ok()) {
            Some(p) => p,
            None => {
                eprintln!("--port needs a number from 0 to 65535");
                return 2;
            }
        },
        None => 0,
    };
    let app = match build_app(false) {
        Ok(app) => app,
        Err(e) => {
            eprintln!("cannot start the app: {e}");
            return 1;
        }
    };
    let state = match app_state(&app, "browser") {
        Ok(s) => s,
        Err(e) => {
            eprintln!("cannot start the app: {e}");
            return 1;
        }
    };
    // Held until the process ends.
    let _lock = match instance::acquire(&state.paths.state_dir) {
        Ok(lock) => Some(lock),
        Err(instance::LockError::Held) => {
            let dir = &state.paths.state_dir;
            let mut error = serde_json::json!({
                "error": instance::busy_message(dir),
                "state_dir": dir,
            });
            let running = std::fs::read_to_string(dir.join(BROWSER_MODE_FILE))
                .ok()
                .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
                .and_then(|v| v.get("url").cloned());
            if let Some(url) = running {
                error["running_at"] = url;
            }
            eprintln!("{error}");
            return 3;
        }
        Err(instance::LockError::Io(e)) => {
            eprintln!(
                "{}",
                serde_json::json!({ "warning": format!("cannot lock the data folder: {e}") })
            );
            None
        }
    };
    let listeners = match server::bind(port) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("cannot listen on 127.0.0.1:{port}: {e}");
            return 1;
        }
    };
    let port = listeners.port();
    let token = server::new_token();
    let url = format!("http://127.0.0.1:{port}/?session={token}");
    let _ = std::fs::create_dir_all(&state.paths.state_dir);
    let _ = std::fs::write(
        state.paths.state_dir.join(BROWSER_MODE_FILE),
        serde_json::json!({ "url": url, "pid": std::process::id() }).to_string(),
    );
    println!("{}", serde_json::json!({ "serving": url }));
    let _ = std::io::stdout().flush();
    if !args.iter().any(|a| a == "--no-browser") {
        // explorer.exe opens a URL in the default browser.
        let _ = std::process::Command::new("explorer.exe").arg(&url).spawn();
    }
    let resolver = app.asset_resolver();
    let known = known_assets(&resolver);
    let assets = Arc::new(server::KnownAssets::new(TauriAssets(resolver), known));
    let cmds = Arc::new(StateCommands(state));
    match server::run(listeners, token, server::Limits::DEFAULT, assets, cmds) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("the server stopped: {e}");
            1
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--self-test") {
        std::process::exit(self_test());
    }
    if args.iter().any(|a| a == "--serve") {
        std::process::exit(serve(&args));
    }
    let app = build_app(true).unwrap_or_else(|e| panic!("cannot start the app: {e}"));
    app.run(|app, event| {
        // Closing the window during a download stops it cleanly, so the
        // OpenStreetMap extract can resume on the next start.
        if let tauri::RunEvent::Exit = event
            && let Some(state) = app.try_state::<Arc<api::AppState>>()
        {
            state.shutdown(std::time::Duration::from_secs(5));
        }
    });
}
