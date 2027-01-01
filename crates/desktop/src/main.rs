use std::{
    env,
    path::PathBuf,
    process::ExitCode,
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

#[cfg(any(target_os = "linux", target_os = "macos"))]
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use rdp_use_daemon::{
    Caller,
    auth_pipe::{
        self, DEVCENTER_CLIENT_ID, DEVCENTER_SIGN_IN_SCOPE, NATIVECLIENT_REDIRECT_URI, PkceSession,
        build_authorize_url, exchange_code_for_refresh_token, parse_nativeclient_redirect,
    },
    mcp::{ClientConfig, DaemonClient},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tao::{
    dpi::LogicalSize,
    event::{Event, WindowEvent},
    event_loop::{ControlFlow, EventLoopBuilder},
    window::WindowBuilder,
};
use wry::WebViewBuilder;

const USAGE: &str = "\
Usage:
  rdp-use-desktop login --tenant TENANT_ID [--login-hint EMAIL] [--scope all|rdp|devcenter] [--daemon-url URL] [--token TOKEN] [--state-dir PATH] [--no-autostart]
  rdp-use-desktop viewer [--daemon-url URL] [--token TOKEN] [--state-dir PATH] [--no-autostart]

Login defaults to --scope all.";

/// Entra offers security keys only to user agents it knows, and WKWebView's own is not one
/// of them.
#[cfg(target_os = "macos")]
const LOGIN_USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Safari/605.1.15";
#[cfg(not(target_os = "macos"))]
const LOGIN_USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/136.0.0.0 Safari/537.36";

#[derive(Debug)]
enum UserEvent {
    RedirectCaptured(Result<String, String>),
    WebAuthnResponse {
        id: String,
        ok: bool,
        payload_json: String,
    },
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum IpcMessage {
    BridgeReady {
        host: String,
    },
    DebugLog {
        message: String,
    },
    WebauthnGet {
        id: String,
        #[serde(rename = "rpId")]
        rp_id: String,
        #[serde(rename = "clientDataJson")]
        client_data_json: String,
        #[serde(rename = "allowCredentials", default)]
        allow_credentials: Vec<String>,
        pin: Option<String>,
    },
}

/// Messages the viewer SPA posts through `window.ipc` inside `rdp-use-desktop viewer`.
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ViewerIpc {
    /// The live desktop canvas gained or lost focus while Human Takeover is armed.
    CanvasFocus { interactive: bool },
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct WebAuthnSuccess {
    credential_id: String,
    client_data_json: String,
    authenticator_data: String,
    signature: String,
    user_handle: Option<String>,
}

fn main() -> ExitCode {
    #[cfg(target_os = "linux")]
    if env::var_os("WEBKIT_DISABLE_DMABUF_RENDERER").is_none() {
        // SAFETY: invoked at process entry before any threads are spawned.
        unsafe { env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1") };
    }
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("rdp-use-desktop: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<std::ffi::OsString> = env::args_os().skip(1).collect();
    match args.first().and_then(|s| s.to_str()) {
        Some("login") => run_login(&args[1..]),
        Some("viewer") => run_viewer(&args[1..]),
        Some("--help" | "-h" | "help") | None => {
            println!("{USAGE}");
            Ok(())
        }
        Some(other) => Err(format!("unknown subcommand '{other}'\n{USAGE}").into()),
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum LoginScope {
    #[default]
    All,
    Rdp,
    DevCenter,
}

#[derive(Clone, Copy)]
enum LoginPhase {
    Rdp,
    DevCenterSilent,
    DevCenterInteractive,
}

struct CommonArgs {
    config: ClientConfig,
    tenant: Option<String>,
    login_hint: Option<String>,
    scope: LoginScope,
}

fn parse_common_args(
    raw_args: &[std::ffi::OsString],
) -> Result<CommonArgs, Box<dyn std::error::Error>> {
    let mut config = ClientConfig::from_env(Caller::LocalOperator);
    config.daemon_bin = Some(daemon_binary());
    let mut tenant = None;
    let mut login_hint = None;
    let mut scope = LoginScope::default();
    let mut iter = raw_args.iter().cloned();
    while let Some(arg) = iter.next() {
        match arg.to_str() {
            Some("--tenant") => {
                tenant = Some(
                    iter.next()
                        .and_then(|v| v.into_string().ok())
                        .ok_or("--tenant needs a tenant ID")?,
                );
            }
            Some("--login-hint") => {
                login_hint = Some(
                    iter.next()
                        .and_then(|v| v.into_string().ok())
                        .ok_or("--login-hint needs an email address")?,
                );
            }
            Some("--scope") => {
                scope = match iter.next().as_deref().and_then(std::ffi::OsStr::to_str) {
                    Some("all") => LoginScope::All,
                    Some("rdp") => LoginScope::Rdp,
                    Some("devcenter") => LoginScope::DevCenter,
                    _ => return Err("--scope needs 'all', 'rdp', or 'devcenter'".into()),
                };
            }
            Some("--daemon-url") => {
                config.daemon_url = Some(
                    iter.next()
                        .and_then(|v| v.into_string().ok())
                        .ok_or("--daemon-url needs a URL")?,
                );
            }
            Some("--token") => {
                config.token = Some(
                    iter.next()
                        .and_then(|v| v.into_string().ok())
                        .ok_or("--token needs a value")?,
                );
            }
            Some("--state-dir") => {
                config.state_dir = PathBuf::from(iter.next().ok_or("--state-dir needs a path")?);
            }
            Some("--no-autostart") => config.autostart = false,
            _ => return Err(format!("unknown option\n{USAGE}").into()),
        }
    }
    Ok(CommonArgs {
        config,
        tenant,
        login_hint,
        scope,
    })
}

/// `rdp-use` next to this binary, or else the one on `PATH`.
fn daemon_binary() -> PathBuf {
    let name = format!("rdp-use{}", env::consts::EXE_SUFFIX);
    env::current_exe()
        .ok()
        .map(|path| path.with_file_name(&name))
        .filter(|path| path.is_file())
        .unwrap_or_else(|| PathBuf::from(name))
}

/// macOS sends Command shortcuts such as paste through the application menu, so
/// without one they do nothing in the WebView. The page still sees them first.
#[cfg(target_os = "macos")]
fn install_menu() -> muda::Result<muda::Menu> {
    use muda::{Menu, PredefinedMenuItem as Item, Submenu};
    let menu = Menu::with_items(&[
        &Submenu::with_items(
            "rdp-use",
            true,
            &[&Item::hide(None), &Item::separator(), &Item::quit(None)],
        )?,
        &Submenu::with_items(
            "Edit",
            true,
            &[
                &Item::undo(None),
                &Item::redo(None),
                &Item::separator(),
                &Item::cut(None),
                &Item::copy(None),
                &Item::paste(None),
                &Item::select_all(None),
            ],
        )?,
        &Submenu::with_items(
            "Window",
            true,
            &[&Item::minimize(None), &Item::close_window(None)],
        )?,
    ])?;
    menu.init_for_nsapp();
    Ok(menu)
}

fn run_viewer(raw_args: &[std::ffi::OsString]) -> Result<(), Box<dyn std::error::Error>> {
    let CommonArgs { config, .. } = parse_common_args(raw_args)?;
    let rt = tokio::runtime::Runtime::new()?;
    let _client = rt.block_on(DaemonClient::connect_or_start(&config))?;
    let state_file = config.state_dir.join("daemon.json");
    let raw = std::fs::read_to_string(&state_file)?;
    let parsed: serde_json::Value = serde_json::from_str(&raw)?;
    let url = parsed["url"]
        .as_str()
        .ok_or("daemon.json missing url")?
        .to_owned();

    // User event: the canvas focus flag changed and the keyboard grab must be re-synced.
    let event_loop = EventLoopBuilder::<()>::with_user_event().build();
    #[cfg(target_os = "macos")]
    let _menu = install_menu()?;
    let focus_proxy = event_loop.create_proxy();
    let canvas_interactive_focused = Arc::new(AtomicBool::new(false));
    let ipc_focus = Arc::clone(&canvas_interactive_focused);
    // Every navigation, reload, and fresh document load clears the canvas focus
    // flag and re-syncs, so a new document never inherits a stale keyboard grab.
    let release_canvas_grab = {
        let focus = Arc::clone(&canvas_interactive_focused);
        let proxy = event_loop.create_proxy();
        Rc::new(move || {
            focus.store(false, Ordering::SeqCst);
            let _ = proxy.send_event(());
        })
    };
    let on_navigation = Rc::clone(&release_canvas_grab);
    let window = WindowBuilder::new()
        .with_title("rdp-use")
        .with_inner_size(LogicalSize::new(1280.0, 820.0))
        .build(&event_loop)?;
    let builder = WebViewBuilder::new()
        .with_url(&url)
        .with_clipboard(true)
        .with_initialization_script(include_str!("viewer_shortcuts.js"))
        .with_navigation_handler(move |_url| {
            on_navigation();
            true
        })
        .with_on_page_load_handler(move |event, _url| {
            if matches!(event, wry::PageLoadEvent::Started) {
                release_canvas_grab();
            }
        })
        .with_ipc_handler(move |req| {
            if let Ok(ViewerIpc::CanvasFocus { interactive }) = serde_json::from_str(req.body())
                && ipc_focus.swap(interactive, Ordering::SeqCst) != interactive
            {
                let _ = focus_proxy.send_event(());
            }
        });
    // WebView2 otherwise handles Ctrl+R, F5, Ctrl+P, and similar keys before page script.
    #[cfg(target_os = "windows")]
    let builder = {
        use wry::WebViewBuilderExtWindows;
        builder.with_browser_accelerator_keys(false)
    };
    let _webview = finish_webview(builder, &window)?;
    let mut grab = KeyboardGrab::default();
    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        let window_focused = match event {
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                grab.release();
                *control_flow = ControlFlow::Exit;
                return;
            }
            Event::WindowEvent {
                event: WindowEvent::Focused(focused),
                ..
            } => focused,
            Event::UserEvent(()) => window.is_focused(),
            _ => return,
        };
        grab.sync(
            &window,
            window_focused && canvas_interactive_focused.load(Ordering::SeqCst),
        );
    });
}

/// Holds a GDK keyboard grab while the takeover-armed canvas has focus, so
/// compositor and window-manager chords (`Alt+Tab`, Super) reach the WebView
/// and from there the guest. On Wayland, GTK requests keyboard-shortcuts-inhibit
/// for the grab. Releasing on focus loss, blur, close, and drop keeps the host
/// desktop from staying grabbed.
#[cfg(target_os = "linux")]
#[derive(Default)]
struct KeyboardGrab {
    seat: Option<gtk::gdk::Seat>,
}

#[cfg(target_os = "linux")]
impl KeyboardGrab {
    fn sync(&mut self, window: &tao::window::Window, want: bool) {
        use gtk::prelude::*;
        use tao::platform::unix::WindowExtUnix;
        if want == self.seat.is_some() {
            return;
        }
        if !want {
            self.release();
            return;
        }
        let Some(gdk_window) = window.gtk_window().window() else {
            return;
        };
        let Some(seat) = gdk_window.display().default_seat() else {
            return;
        };
        match seat.grab(
            &gdk_window,
            gtk::gdk::SeatCapabilities::KEYBOARD,
            true,
            None,
            None,
            None,
        ) {
            gtk::gdk::GrabStatus::Success => self.seat = Some(seat),
            status => eprintln!(
                "rdp-use-desktop: keyboard grab unavailable ({status}); host shortcuts stay local"
            ),
        }
    }

    fn release(&mut self) {
        use gtk::prelude::*;
        if let Some(seat) = self.seat.take() {
            seat.ungrab();
        }
    }
}

#[cfg(target_os = "linux")]
impl Drop for KeyboardGrab {
    fn drop(&mut self) {
        self.release();
    }
}

/// WebView2 and WKWebView deliver in-window chords to page script once browser
/// accelerators are off; chords the host OS reserves (`Alt+Tab`, the Windows
/// key) stay with the host because these platforms have no window keyboard grab.
#[cfg(not(target_os = "linux"))]
#[derive(Default)]
struct KeyboardGrab {}

#[cfg(not(target_os = "linux"))]
impl KeyboardGrab {
    fn sync(&mut self, _window: &tao::window::Window, _want: bool) {}

    fn release(&mut self) {}
}

fn run_login(raw_args: &[std::ffi::OsString]) -> Result<(), Box<dyn std::error::Error>> {
    let CommonArgs {
        config,
        tenant,
        login_hint,
        scope,
    } = parse_common_args(raw_args)?;
    let tenant_id = tenant.ok_or("--tenant TENANT_ID is required")?;

    let first_pkce = PkceSession::generate();
    let mut dc_pkce = (scope == LoginScope::All).then(PkceSession::generate);
    let devcenter_authorize_url = |pkce: &PkceSession, prompt| {
        auth_pipe::build_authorize_url_with_prompt(
            DEVCENTER_CLIENT_ID,
            DEVCENTER_SIGN_IN_SCOPE,
            &tenant_id,
            login_hint.as_deref(),
            pkce,
            prompt,
        )
    };
    let (mut phase, auth_url) = match scope {
        LoginScope::All | LoginScope::Rdp => (
            LoginPhase::Rdp,
            build_authorize_url(&tenant_id, login_hint.as_deref(), &first_pkce)?,
        ),
        LoginScope::DevCenter => (
            LoginPhase::DevCenterInteractive,
            devcenter_authorize_url(&first_pkce, None)?,
        ),
    };
    let expected_state = Arc::new(Mutex::new(first_pkce.state.clone()));
    let nav_state = Arc::clone(&expected_state);

    eprintln!("Opening embedded WebView for operator FIDO2 sign-in...");
    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    #[cfg(target_os = "macos")]
    let _menu = install_menu()?;
    let nav_proxy = event_loop.create_proxy();
    let ipc_proxy = event_loop.create_proxy();

    let window = WindowBuilder::new()
        .with_title(match scope {
            LoginScope::All => "rdp-use — Sign in with FIDO2",
            LoginScope::Rdp => "rdp-use — FIDO2 Sign-in",
            LoginScope::DevCenter => "rdp-use — Azure Dev Center Sign-In",
        })
        .with_inner_size(LogicalSize::new(520.0, 680.0))
        .build(&event_loop)?;

    let debug_auth = env::var_os("RDP_USE_DEBUG_AUTH").is_some();
    let hint_for_ipc = login_hint.clone();
    let builder = WebViewBuilder::new()
        .with_devtools(debug_auth)
        .with_user_agent(LOGIN_USER_AGENT)
        .with_url(&auth_url)
        .with_navigation_handler(move |url| {
            if debug_auth && let Some(without_query) = url.split('?').next() {
                eprintln!("rdp-use-desktop: nav -> {without_query}");
            }
            if url.starts_with(NATIVECLIENT_REDIRECT_URI) {
                let parsed = parse_nativeclient_redirect(&url, &nav_state.lock().unwrap());
                let _ = nav_proxy.send_event(UserEvent::RedirectCaptured(parsed));
                return false;
            }
            true
        })
        .with_ipc_handler(move |req| {
            let body = req.body().to_owned();
            let proxy = ipc_proxy.clone();
            let hint = hint_for_ipc.clone();
            std::thread::spawn(move || match serde_json::from_str::<IpcMessage>(&body) {
                Ok(IpcMessage::BridgeReady { host }) => {
                    if debug_auth {
                        eprintln!("rdp-use-desktop: WebAuthn CTAP2 bridge active on {host}");
                    }
                }
                Ok(IpcMessage::DebugLog { message }) => {
                    if debug_auth {
                        eprintln!("rdp-use-desktop: [js] {message}");
                    }
                }
                Ok(IpcMessage::WebauthnGet {
                    id,
                    rp_id,
                    client_data_json,
                    allow_credentials,
                    pin,
                }) => {
                    let event = match perform_ctap2_assertion(
                        &rp_id,
                        &client_data_json,
                        &allow_credentials,
                        pin.as_deref(),
                        hint.as_deref(),
                    ) {
                        Ok(success) => UserEvent::WebAuthnResponse {
                            id,
                            ok: true,
                            payload_json: serde_json::to_string(&success)
                                .unwrap_or_else(|_| "{}".to_owned()),
                        },
                        Err(err) => UserEvent::WebAuthnResponse {
                            id,
                            ok: false,
                            payload_json: serde_json::to_string(&err)
                                .unwrap_or_else(|_| "\"CTAP2 error\"".to_owned()),
                        },
                    };
                    let _ = proxy.send_event(event);
                }
                Err(err) => {
                    eprintln!("rdp-use-desktop: invalid IPC payload: {err}");
                }
            });
        });

    // Neither WebKitGTK nor WKWebView offers security keys to this page. Apple keeps them for
    // web browsers.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let builder = builder.with_initialization_script(include_str!("webauthn_bridge.js"));

    let webview = finish_webview(builder, &window)?;
    let mut rdp_code = None;
    let mut captured = None;

    use tao::platform::run_return::EventLoopExtRunReturn;
    let mut event_loop = event_loop;
    event_loop.run_return(|event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        match event {
            Event::UserEvent(UserEvent::RedirectCaptured(result)) => {
                let (next_phase, prompt) = match (phase, result) {
                    (LoginPhase::Rdp, Ok(code)) if scope == LoginScope::All => {
                        rdp_code = Some(code);
                        (LoginPhase::DevCenterSilent, Some("none"))
                    }
                    (LoginPhase::DevCenterSilent, Err(err)) if silent_needs_interaction(&err) => {
                        dc_pkce = Some(PkceSession::generate());
                        (LoginPhase::DevCenterInteractive, None)
                    }
                    (_, result) => {
                        captured = Some(result);
                        *control_flow = ControlFlow::Exit;
                        return;
                    }
                };
                let pkce = dc_pkce.as_ref().expect("Dev Center handoff PKCE session");
                let navigation = devcenter_authorize_url(pkce, prompt).and_then(|url| {
                    *expected_state.lock().unwrap() = pkce.state.clone();
                    phase = next_phase;
                    // Navigate the same WebView so Entra sees the MSRDC sign-in cookie.
                    webview
                        .load_url(&url)
                        .map_err(|err| format!("could not open Dev Center sign-in: {err}"))
                });
                if let Err(err) = navigation {
                    captured = Some(Err(err));
                    *control_flow = ControlFlow::Exit;
                }
            }
            Event::UserEvent(UserEvent::WebAuthnResponse {
                id,
                ok,
                payload_json,
            }) => {
                let id_json = serde_json::to_string(&id).unwrap_or_else(|_| "\"\"".to_owned());
                let script = format!(
                    "window.__rdpUseWebAuthnCallback && window.__rdpUseWebAuthnCallback({id_json}, {ok}, {payload_json});"
                );
                if let Err(err) = webview.evaluate_script(&script) {
                    eprintln!("rdp-use-desktop: evaluate_script failed: {err}");
                }
            }
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                captured = Some(Err("sign-in window closed before completion".to_owned()));
                *control_flow = ControlFlow::Exit;
            }
            // Quitting a macOS application ends the process with success before the loop returns.
            Event::LoopDestroyed if captured.is_none() => {
                eprintln!("rdp-use-desktop: sign-in window closed before completion");
                std::process::exit(1);
            }
            _ => {}
        }
    });

    let code = captured.ok_or("sign-in did not complete")??;
    let rt = tokio::runtime::Runtime::new()?;
    let result = rt.block_on(async {
        if scope == LoginScope::All {
            eprintln!("Captured nativeclient redirects; exchanging authorization codes...");
            let rdp_code = rdp_code.expect("captured RDP code before Dev Center handoff");
            let dc_pkce = dc_pkce.expect("Dev Center handoff PKCE session");
            let (rdp_token, dc_token) = tokio::try_join!(
                exchange_code_for_refresh_token(&tenant_id, &rdp_code, &first_pkce.verifier),
                exchange_devcenter_code(&tenant_id, &code, &dc_pkce.verifier),
            )?;

            let client = DaemonClient::connect_or_start(&config).await?;
            let rdp_import = json!({ "tenantId": tenant_id, "refreshToken": rdp_token });
            let dc_import = json!({ "tenantId": tenant_id, "refreshToken": dc_token });
            let (rdp_status, dc_status) = tokio::join!(
                client.post_json("/auth/import", &rdp_import),
                client.post_json("/devbox/auth/import", &dc_import),
            );
            let rdp_status = rdp_status.map_err(|err| format!("RDP vault import failed: {err}"))?;
            let dc_status =
                dc_status.map_err(|err| format!("Dev Center vault import failed: {err}"))?;
            Ok(json!({ "rdp": rdp_status, "devCenter": dc_status }))
        } else {
            eprintln!("Captured nativeclient redirect; exchanging authorization code...");
            let (refresh_token, import_path, status_label) = if scope == LoginScope::Rdp {
                (
                    exchange_code_for_refresh_token(&tenant_id, &code, &first_pkce.verifier)
                        .await?,
                    "/auth/import",
                    "Vault status",
                )
            } else {
                (
                    exchange_devcenter_code(&tenant_id, &code, &first_pkce.verifier).await?,
                    "/devbox/auth/import",
                    "Dev Center auth status",
                )
            };
            let client = DaemonClient::connect_or_start(&config).await?;
            let result = client
                .post_json(
                    import_path,
                    &json!({ "tenantId": tenant_id, "refreshToken": refresh_token }),
                )
                .await?;
            eprintln!("{status_label}:");
            Ok::<_, String>(result)
        }
    })?;
    println!("{}", serde_json::to_string_pretty(&result)?);
    Ok(())
}

fn silent_needs_interaction(err: &str) -> bool {
    err.strip_prefix("Entra sign-in returned error '")
        .and_then(|err| err.split_once("': "))
        .is_some_and(|(code, _)| {
            matches!(
                code,
                "interaction_required"
                    | "login_required"
                    | "consent_required"
                    | "account_selection_required"
            )
        })
}

async fn exchange_devcenter_code(
    tenant_id: &str,
    code: &str,
    verifier: &str,
) -> Result<String, String> {
    auth_pipe::exchange_code_for_refresh_token_for(
        DEVCENTER_CLIENT_ID,
        DEVCENTER_SIGN_IN_SCOPE,
        tenant_id,
        code,
        verifier,
    )
    .await
}

#[cfg(target_os = "linux")]
fn finish_webview(
    builder: WebViewBuilder<'_>,
    window: &tao::window::Window,
) -> Result<wry::WebView, wry::Error> {
    use tao::platform::unix::WindowExtUnix;
    use wry::WebViewBuilderExtUnix;
    let vbox = window
        .default_vbox()
        .expect("tao GTK window must provide default_vbox");
    builder.build_gtk(vbox)
}

#[cfg(not(target_os = "linux"))]
fn finish_webview(
    builder: WebViewBuilder<'_>,
    window: &tao::window::Window,
) -> Result<wry::WebView, wry::Error> {
    builder.build(window)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn perform_ctap2_assertion(
    rp_id: &str,
    client_data_json: &str,
    allow_credentials: &[String],
    pin: Option<&str>,
    login_hint: Option<&str>,
) -> Result<WebAuthnSuccess, String> {
    use ctap_hid_fido2::{Cfg, FidoKeyHidFactory, fidokey::GetAssertionArgsBuilder};

    let device = FidoKeyHidFactory::create(&Cfg::init())
        .map_err(|e| format!("no FIDO2 security key found: {e}"))?;

    let mut builder = GetAssertionArgsBuilder::new(rp_id, client_data_json.as_bytes());
    for cred_b64 in allow_credentials {
        if let Ok(bytes) = URL_SAFE_NO_PAD.decode(cred_b64) {
            builder = builder.add_credential_id(&bytes);
        }
    }
    if let Some(pin) = pin.filter(|p| !p.is_empty()) {
        builder = builder.pin(pin);
    }
    let args = builder.build();

    let assertions = device
        .get_assertion_with_args(&args)
        .map_err(|e| format!("security key assertion failed: {e}"))?;

    let chosen = if let Some(hint) = login_hint {
        assertions
            .iter()
            .find(|a| a.user.name.eq_ignore_ascii_case(hint))
            .or_else(|| assertions.first())
    } else {
        assertions.first()
    }
    .ok_or_else(|| "security key returned no matching assertion".to_owned())?;

    let cred_id = if !chosen.credential_id.is_empty() {
        chosen.credential_id.clone()
    } else if let Some(first_allow) = allow_credentials.first() {
        URL_SAFE_NO_PAD.decode(first_allow).unwrap_or_default()
    } else {
        Vec::new()
    };

    let user_handle = (!chosen.user.id.is_empty()).then(|| URL_SAFE_NO_PAD.encode(&chosen.user.id));

    Ok(WebAuthnSuccess {
        credential_id: URL_SAFE_NO_PAD.encode(&cred_id),
        client_data_json: URL_SAFE_NO_PAD.encode(client_data_json.as_bytes()),
        authenticator_data: URL_SAFE_NO_PAD.encode(&chosen.auth_data),
        signature: URL_SAFE_NO_PAD.encode(&chosen.signature),
        user_handle,
    })
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn perform_ctap2_assertion(
    _rp_id: &str,
    _client_data_json: &str,
    _allow_credentials: &[String],
    _pin: Option<&str>,
    _login_hint: Option<&str>,
) -> Result<WebAuthnSuccess, String> {
    Err("native OS WebView handles WebAuthn on this platform".to_owned())
}
