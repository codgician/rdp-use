use std::{
    env,
    io::{self, IsTerminal},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    path::PathBuf,
    process::ExitCode,
    sync::Arc,
};

use rdp_use_daemon::{
    Caller, DaemonConfig, DaemonCore,
    eval::{
        EVAL_SCHEMA_VERSION, EvalOptions, EvalRunSummary, diff_runs, list_scenarios, run_scenario,
    },
    mcp::{
        ClientConfig, DaemonClient, DaemonStateFile, default_state_dir, run_stdio_server,
        write_daemon_state,
    },
    server::{AgentAccess, AuthLoginScope, ServerConfig, serve},
};
use rdp_use_protocol::{CanonicalTarget, RecordingDetail};
use serde_json::json;
use tokio::net::TcpListener;
use uuid::Uuid;

const USAGE: &str = "\
Usage:
  rdp-use daemon [--listen LOOPBACK:PORT] [--worker-bin PATH] [--worker-backend mock|freerdp] [--worker-arg ARG]... [--recording metadata|full] [--recording-dir PATH] [--vault-path PATH] [--rdp-credentials-file PATH] [--viewer-dir PATH] [--state-dir PATH]
  rdp-use mcp [--daemon-url URL] [--token AGENT_TOKEN] [--state-dir PATH] [--no-autostart]
  rdp-use trust [CANONICAL_TARGET] [--daemon-url URL] [--token TOKEN] [--state-dir PATH]
  rdp-use auth status [--scope all|rdp|devcenter] [--daemon-url URL] [--token TOKEN] [--state-dir PATH]
  rdp-use auth login --tenant TENANT_ID [--login-hint EMAIL] [--scope all|rdp|devcenter] [--daemon-url URL] [--token TOKEN] [--state-dir PATH]
  rdp-use auth import --tenant TENANT_ID [--scope rdp|devcenter] [--daemon-url URL] [--token TOKEN] [--state-dir PATH]
  rdp-use eval list
  rdp-use eval run --scenario NAME --target CANONICAL_TARGET [--guest-scratch-dir DIR] [--open --user USER] [--out PATH] [--baseline PATH] [--daemon-url URL] [--token AGENT_TOKEN] [--state-dir PATH] [--no-autostart]
  rdp-use eval diff BASELINE_JSON CANDIDATE_JSON

Trust lists the server certificates waiting for a person, or asks you to confirm the one from CANONICAL_TARGET.
For Direct RDP automation, name an operator-only credentials file with --rdp-credentials-file or RDP_USE_RDP_CREDENTIALS_FILE, never a password on the command line or in MCP.
A full recording keeps screenshots, typed text, clipboard, commands, and their output on this machine; the default keeps metadata only.
Auth login and status default to --scope all; auth import defaults to --scope rdp.
Eval run exits non-zero when the scenario fails or, with --baseline, regresses; eval diff exits non-zero on regressions.";
#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("rdp-use: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<std::ffi::OsString> = env::args_os().skip(1).collect();
    match args.first().and_then(|s| s.to_str()) {
        Some("daemon") => run_daemon(&args[1..]).await,
        Some("mcp") => run_mcp(&args[1..]).await,
        Some("trust") => run_trust(&args[1..]).await,
        Some("auth") => run_auth(&args[1..]).await,
        Some("eval") => run_eval(&args[1..]).await,
        Some("--help" | "-h" | "help") | None => {
            println!("{USAGE}");
            Ok(())
        }
        Some(other) => Err(format!("unknown subcommand '{other}'\n{USAGE}").into()),
    }
}

async fn run_daemon(raw_args: &[std::ffi::OsString]) -> Result<(), Box<dyn std::error::Error>> {
    let mut listen: SocketAddr = env::var("RDP_USE_LISTEN")
        .unwrap_or_else(|_| "127.0.0.1:7312".to_owned())
        .parse()?;
    let mut state_dir = default_state_dir();
    let mut recording_dir = env::var_os("RDP_USE_RECORDING_DIR")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from);
    let mut daemon = DaemonConfig {
        recording: match env::var("RDP_USE_RECORDING") {
            Ok(detail) if !detail.is_empty() => detail.parse()?,
            _ => RecordingDetail::default(),
        },
        vault_path: env::var_os("RDP_USE_VAULT_PATH")
            .map(PathBuf::from)
            .or_else(|| Some(state_dir.join("rdp-vault.json")))
            .filter(|path| !path.as_os_str().is_empty()),
        rdp_credentials_file: env::var_os("RDP_USE_RDP_CREDENTIALS_FILE")
            .filter(|path| !path.is_empty())
            .map(PathBuf::from),
        ..DaemonConfig::default()
    };
    let mut worker_backend = None;
    let mut viewer_dir = env::var_os("RDP_USE_VIEWER_DIR")
        .map(PathBuf::from)
        .or_else(|| {
            let directory = PathBuf::from("apps/viewer/dist");
            directory.is_dir().then_some(directory)
        });

    let mut iter = raw_args.iter().cloned();
    while let Some(arg) = iter.next() {
        match arg.to_str() {
            Some("--listen") => {
                listen = iter
                    .next()
                    .and_then(|value| value.into_string().ok())
                    .ok_or("--listen needs a loopback address and port")?
                    .parse()?;
            }
            Some("--worker-bin") => {
                daemon.worker.binary =
                    PathBuf::from(iter.next().ok_or("--worker-bin needs a path")?)
            }
            Some("--worker-backend") => {
                worker_backend = Some(iter.next().ok_or("--worker-backend needs a value")?);
            }
            Some("--worker-arg") => daemon
                .worker
                .args
                .push(iter.next().ok_or("--worker-arg needs a value")?),
            Some("--recording") => {
                daemon.recording = iter
                    .next()
                    .and_then(|value| value.into_string().ok())
                    .ok_or("--recording needs 'metadata' or 'full'")?
                    .parse()?;
            }
            Some("--recording-dir") => {
                recording_dir = Some(PathBuf::from(
                    iter.next().ok_or("--recording-dir needs a path")?,
                ))
            }
            Some("--vault-path") => {
                let path = iter.next().ok_or("--vault-path needs a path")?;
                daemon.vault_path = (!path.is_empty()).then(|| PathBuf::from(path));
            }
            Some("--rdp-credentials-file") => {
                daemon.rdp_credentials_file = Some(PathBuf::from(
                    iter.next().ok_or("--rdp-credentials-file needs a path")?,
                ));
            }
            Some("--viewer-dir") => {
                viewer_dir = Some(PathBuf::from(
                    iter.next().ok_or("--viewer-dir needs a path")?,
                ))
            }
            Some("--state-dir") => {
                state_dir = PathBuf::from(iter.next().ok_or("--state-dir needs a path")?);
            }
            Some("--bootstrap-drive-dir") => {
                daemon.worker.bootstrap_drive_dir = Some(PathBuf::from(
                    iter.next().ok_or("--bootstrap-drive-dir needs a path")?,
                ));
            }
            Some("--help" | "-h") => {
                println!("{USAGE}");
                return Ok(());
            }
            _ => return Err(format!("unknown daemon option\n{USAGE}").into()),
        }
    }

    daemon.recording_dir = recording_dir.unwrap_or_else(|| state_dir.join("recordings"));
    daemon.certificates_path = Some(state_dir.join("confirmed-certificates.json"));
    if let Some(backend) = worker_backend.or_else(|| env::var_os("RDP_USE_WORKER_BACKEND")) {
        if !matches!(backend.to_str(), Some("mock" | "freerdp")) {
            return Err("worker backend must be mock or freerdp".into());
        }
        daemon.worker.args.extend(["--backend".into(), backend]);
    }
    if !matches!(
        listen.ip(),
        IpAddr::V4(Ipv4Addr::LOCALHOST) | IpAddr::V6(Ipv6Addr::LOCALHOST)
    ) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "listener must be bound to 127.0.0.1 or ::1",
        )
        .into());
    }
    let agent_targets = match env::var("RDP_USE_AGENT_TARGETS") {
        Ok(targets) if !targets.is_empty() => Some(
            targets
                .split(',')
                .map(str::parse)
                .collect::<Result<_, _>>()?,
        ),
        _ => None,
    };
    let token = |variable| {
        env::var(variable)
            .ok()
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| Uuid::new_v4().simple().to_string())
    };
    let operator_token = token("RDP_USE_TOKEN");
    let agent_token = token("RDP_USE_AGENT_TOKEN");
    let server = ServerConfig {
        token: Some(operator_token.clone()),
        agent: Some(AgentAccess {
            token: agent_token.clone(),
            targets: agent_targets,
        }),
        viewer_dir,
    };
    let listener = TcpListener::bind(listen).await?;
    let addr = listener.local_addr()?;
    let url = format!("http://{addr}");
    if let Err(err) = write_daemon_state(
        &state_dir,
        &DaemonStateFile {
            url: url.clone(),
            operator_token,
            agent_token,
            pid: std::process::id(),
        },
    ) {
        eprintln!("rdp-use: warning: could not write daemon state file: {err}");
    }
    if daemon.recording == RecordingDetail::Full {
        eprintln!(
            "rdp-use: full recording: screenshots, typed text, clipboard, commands, and output are kept in {}",
            daemon.recording_dir.display()
        );
    }
    eprintln!("rdp-use daemon listening on {url}");
    serve(listener, Arc::new(DaemonCore::new(daemon)), server).await?;
    Ok(())
}

async fn run_mcp(raw_args: &[std::ffi::OsString]) -> Result<(), Box<dyn std::error::Error>> {
    let mut config = ClientConfig::from_env(Caller::Agent);
    let mut iter = raw_args.iter().cloned();
    while let Some(arg) = iter.next() {
        match arg.to_str() {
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
            Some("--help" | "-h") => {
                println!("{USAGE}");
                return Ok(());
            }
            _ => return Err(format!("unknown mcp option\n{USAGE}").into()),
        }
    }

    let client = DaemonClient::connect_or_start(&config).await?;
    run_stdio_server(client).await?;
    Ok(())
}

async fn run_trust(raw_args: &[std::ffi::OsString]) -> Result<(), Box<dyn std::error::Error>> {
    let mut config = ClientConfig::from_env(Caller::LocalOperator);
    // A daemon that is not running has no certificate waiting.
    config.autostart = false;
    let mut target: Option<CanonicalTarget> = None;
    let mut iter = raw_args.iter().cloned();
    while let Some(arg) = iter.next() {
        let mut value = |message: &'static str| {
            iter.next()
                .and_then(|value| value.into_string().ok())
                .ok_or(message)
        };
        match arg.to_str() {
            Some("--daemon-url") => {
                config.daemon_url = Some(value("--daemon-url needs a URL")?);
            }
            Some("--token") => config.token = Some(value("--token needs a value")?),
            Some("--state-dir") => {
                config.state_dir = PathBuf::from(value("--state-dir needs a path")?);
            }
            Some("--help" | "-h") => {
                println!("{USAGE}");
                return Ok(());
            }
            Some(value) if !value.starts_with('-') && target.is_none() => {
                target = Some(value.parse()?);
            }
            _ => return Err(format!("unknown trust option\n{USAGE}").into()),
        }
    }

    let client = DaemonClient::connect_or_start(&config).await?;
    let pending = client.get_json("/certificates/pending").await?;
    let pending = pending["certificates"]
        .as_array()
        .ok_or("the daemon sent an unexpected reply")?;
    let Some(target) = target else {
        if pending.is_empty() {
            println!("No server certificate is waiting for confirmation.");
        }
        for certificate in pending {
            print_certificate(certificate);
        }
        return Ok(());
    };
    let certificate = pending
        .iter()
        .find(|certificate| certificate["targetId"] == target.as_str())
        .ok_or_else(|| {
            format!("no certificate from {target} is waiting for confirmation; try to connect to it first")
        })?;
    print_certificate(certificate);
    if !io::stdin().is_terminal() {
        return Err("a person has to confirm this certificate at a terminal".into());
    }
    println!(
        "Compare it with the certificate on the server, or make sure that you reach the server over a network you trust."
    );
    eprint!("Type yes to trust it from now on: ");
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    if !answer.trim().eq_ignore_ascii_case("yes") {
        return Err("the certificate was not confirmed".into());
    }
    client
        .post_json(
            "/certificates/confirm",
            &json!({ "targetId": target, "sha256": certificate["sha256"] }),
        )
        .await?;
    println!("Confirmed. Open the session again.");
    Ok(())
}

fn print_certificate(certificate: &serde_json::Value) {
    let text = |key: &str| certificate[key].as_str().unwrap_or_default();
    println!("{}\n  SHA-256 {}", text("targetId"), text("sha256"));
    if certificate["confirmedSha256"].is_string() {
        println!(
            "  WARNING: this differs from the certificate you confirmed before. Another machine may be posing as this one.\n  Before  {}",
            text("confirmedSha256")
        );
    }
}

async fn run_auth(raw_args: &[std::ffi::OsString]) -> Result<(), Box<dyn std::error::Error>> {
    let sub = raw_args
        .first()
        .and_then(|s| s.to_str())
        .ok_or_else(|| format!("auth requires 'status', 'login', or 'import'\n{USAGE}"))?;
    let mut config = ClientConfig::from_env(Caller::LocalOperator);
    let mut tenant: Option<String> = None;
    let mut scope = if sub == "import" {
        AuthLoginScope::Rdp
    } else {
        AuthLoginScope::All
    };
    let mut iter = raw_args[1..].iter().cloned();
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
                let _ = iter
                    .next()
                    .and_then(|v| v.into_string().ok())
                    .ok_or("--login-hint needs an email address")?;
            }
            Some("--scope") => {
                scope = match iter.next().as_deref().and_then(std::ffi::OsStr::to_str) {
                    Some("all") => AuthLoginScope::All,
                    Some("rdp") => AuthLoginScope::Rdp,
                    Some("devcenter") => AuthLoginScope::Devcenter,
                    _ if sub == "import" => return Err("--scope needs 'rdp' or 'devcenter'".into()),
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
            _ => return Err(format!("unknown auth option\n{USAGE}").into()),
        }
    }

    match sub {
        "status" => {
            let client = DaemonClient::connect_or_start(&config).await?;
            let status = match scope {
                AuthLoginScope::All => {
                    let (rdp, devcenter) = tokio::try_join!(
                        client.get_json("/auth/status"),
                        client.get_json("/devbox/auth/status"),
                    )?;
                    json!({ "rdp": rdp, "devCenter": devcenter })
                }
                AuthLoginScope::Rdp => client.get_json("/auth/status").await?,
                AuthLoginScope::Devcenter => client.get_json("/devbox/auth/status").await?,
            };
            println!("{}", serde_json::to_string_pretty(&status)?);
            Ok(())
        }
        "login" => {
            let _ = tenant.as_deref().ok_or("--tenant TENANT_ID is required")?;
            let desktop_bin = env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(|dir| dir.join("rdp-use-desktop")))
                .filter(|p| p.is_file())
                .unwrap_or_else(|| PathBuf::from("rdp-use-desktop"));
            let status = std::process::Command::new(&desktop_bin)
                .arg("login")
                .args(&raw_args[1..])
                .status()
                .map_err(|err| {
                    format!(
                        "could not launch embedded desktop sign-in helper '{}': {err} (build `rdp-use-desktop` or use `rdp-use auth import`)",
                        desktop_bin.display()
                    )
                })?;
            if status.success() {
                Ok(())
            } else {
                Err("embedded FIDO2 sign-in did not complete".into())
            }
        }
        "import" => {
            let path = match scope {
                AuthLoginScope::Rdp => "/auth/import",
                AuthLoginScope::Devcenter => "/devbox/auth/import",
                AuthLoginScope::All => {
                    return Err(
                        "auth import reads one token from stdin; use --scope rdp or --scope devcenter"
                            .into(),
                    );
                }
            };
            let tenant_id = tenant.ok_or("--tenant TENANT_ID is required")?;
            let mut rt = String::new();
            io::Read::read_to_string(&mut io::stdin(), &mut rt)?;
            let refresh_token = rt.trim();
            if refresh_token.is_empty() {
                return Err("expected refresh token on stdin".into());
            }
            let client = DaemonClient::connect_or_start(&config).await?;
            let result = client
                .post_json(
                    path,
                    &json!({ "tenantId": tenant_id, "refreshToken": refresh_token }),
                )
                .await?;
            println!("{}", serde_json::to_string_pretty(&result)?);
            Ok(())
        }
        other => Err(format!("unknown auth subcommand '{other}'\n{USAGE}").into()),
    }
}

async fn run_eval(raw_args: &[std::ffi::OsString]) -> Result<(), Box<dyn std::error::Error>> {
    let sub = raw_args
        .first()
        .and_then(|s| s.to_str())
        .ok_or_else(|| format!("eval requires 'list', 'run', or 'diff'\n{USAGE}"))?;
    match sub {
        "list" => {
            println!("{}", serde_json::to_string_pretty(&list_scenarios())?);
            Ok(())
        }
        "diff" => {
            let [baseline, candidate] = &raw_args[1..] else {
                return Err(
                    format!("eval diff needs BASELINE_JSON CANDIDATE_JSON\n{USAGE}").into(),
                );
            };
            let baseline = load_eval_summary(baseline)?;
            let candidate = load_eval_summary(candidate)?;
            let diff = diff_runs(&baseline, &candidate)?;
            println!("{}", serde_json::to_string_pretty(&diff)?);
            if diff.regressions.is_empty() {
                Ok(())
            } else {
                Err(format!("{} regression(s) against baseline", diff.regressions.len()).into())
            }
        }
        "run" => run_eval_scenario(&raw_args[1..]).await,
        other => Err(format!("unknown eval subcommand '{other}'\n{USAGE}").into()),
    }
}

async fn run_eval_scenario(
    raw_args: &[std::ffi::OsString],
) -> Result<(), Box<dyn std::error::Error>> {
    // Scenarios stand in for an agent, so they run with an agent's identity.
    let mut config = ClientConfig::from_env(Caller::Agent);
    let mut scenario = None;
    let mut target = None;
    let mut options = EvalOptions::default();
    let mut open = false;
    let mut user = None;
    let mut out = None;
    let mut baseline = None;
    let mut iter = raw_args.iter().cloned();
    while let Some(arg) = iter.next() {
        let mut value = |what: &str| {
            iter.next()
                .and_then(|v| v.into_string().ok())
                .ok_or_else(|| format!("{} needs {what}", arg.to_string_lossy()))
        };
        match arg.to_str() {
            Some("--scenario") => scenario = Some(value("a scenario name")?),
            Some("--target") => target = Some(value("a canonical target")?),
            Some("--guest-scratch-dir") => {
                options.guest_scratch_dir = Some(value("an absolute guest directory")?);
            }
            Some("--open") => open = true,
            Some("--user") => user = Some(value("a user name")?),
            Some("--out") => out = Some(PathBuf::from(value("a path")?)),
            Some("--baseline") => baseline = Some(PathBuf::from(value("a path")?)),
            Some("--daemon-url") => config.daemon_url = Some(value("a URL")?),
            Some("--token") => config.token = Some(value("a value")?),
            Some("--state-dir") => config.state_dir = PathBuf::from(value("a path")?),
            Some("--no-autostart") => config.autostart = false,
            Some("--help" | "-h") => {
                println!("{USAGE}");
                return Ok(());
            }
            _ => return Err(format!("unknown eval run option\n{USAGE}").into()),
        }
    }
    let scenario = scenario.ok_or("--scenario NAME is required")?;
    let target = target
        .ok_or("--target CANONICAL_TARGET is required")?
        .parse::<rdp_use_protocol::CanonicalTarget>()?;
    options.open_user = match (open, user) {
        (true, Some(user)) => Some(user),
        (true, None) => return Err("--open needs --user USER".into()),
        (false, Some(_)) => return Err("--user is only valid with --open".into()),
        (false, None) => None,
    };
    let baseline = baseline.map(load_eval_summary).transpose()?;
    if let Some(baseline) = &baseline
        && baseline.scenario != scenario
    {
        return Err(format!(
            "baseline is for scenario '{}', not '{scenario}'",
            baseline.scenario
        )
        .into());
    }

    let client = DaemonClient::connect_or_start(&config).await?;
    let summary = run_scenario(&client, &scenario, &target, &options).await?;
    if let Some(path) = &out {
        std::fs::write(path, serde_json::to_vec_pretty(&summary)?)?;
    }
    let diff = baseline
        .map(|baseline| diff_runs(&baseline, &summary))
        .transpose()?;
    let regressions = diff.as_ref().map_or(0, |diff| diff.regressions.len());
    let mut report = json!({ "summary": summary });
    if let Some(diff) = diff {
        report["diff"] = serde_json::to_value(diff)?;
    }
    println!("{}", serde_json::to_string_pretty(&report)?);
    if !summary.passed {
        Err(format!("scenario '{}' failed", summary.scenario).into())
    } else if regressions > 0 {
        Err(format!("{regressions} regression(s) against baseline").into())
    } else {
        Ok(())
    }
}

fn load_eval_summary(
    path: impl AsRef<std::path::Path>,
) -> Result<EvalRunSummary, Box<dyn std::error::Error>> {
    let path = path.as_ref();
    let summary: EvalRunSummary = serde_json::from_slice(&std::fs::read(path)?)
        .map_err(|err| format!("{}: invalid eval summary: {err}", path.display()))?;
    // Fail on the file, before any daemon work; `diff_runs` re-checks summaries
    // from any source.
    if summary.schema_version != EVAL_SCHEMA_VERSION {
        return Err(format!(
            "{}: unsupported eval schema version {}",
            path.display(),
            summary.schema_version
        )
        .into());
    }
    Ok(summary)
}
