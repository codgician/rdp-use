#![cfg_attr(windows, windows_subsystem = "windows")]

use std::process::ExitCode;

use rdp_use_companion::COMPANION_VERSION;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let background = args.iter().any(|a| a == "--background");

    #[cfg(windows)]
    rdp_use_companion::win32::initialize_process(background);

    if args.iter().any(|arg| arg == "--version" || arg == "-V") {
        println!(
            "rdp-use-companion {} ({}/{})",
            COMPANION_VERSION,
            std::env::consts::OS,
            std::env::consts::ARCH
        );
        return ExitCode::SUCCESS;
    }

    if args.first().map(String::as_str) == Some("autostart") {
        #[cfg(windows)]
        {
            match rdp_use_companion::win32::autostart_execute(&args[1..]) {
                Ok(val) => {
                    println!(
                        "{}",
                        serde_json::to_string(&val).unwrap_or_else(|_| val.to_string())
                    );
                    return ExitCode::SUCCESS;
                }
                Err(err) => {
                    eprintln!("{err}");
                    return ExitCode::FAILURE;
                }
            }
        }
        #[cfg(not(windows))]
        {
            eprintln!("AUTOSTART_WINDOWS_ONLY: autostart is only supported on Windows");
            return ExitCode::FAILURE;
        }
    }

    let _ = background;

    #[cfg(windows)]
    {
        use rdp_use_companion::update::UpdateConfig;
        use std::{
            path::PathBuf,
            sync::{Arc, Mutex},
        };

        let install_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(PathBuf::from))
            .unwrap_or_else(|| PathBuf::from(r"C:\Program Files\RdpUse\Companion"));
        let update_cfg = UpdateConfig {
            release_artifact: PathBuf::from(r"\\tsclient\RdpUseRelease\rdp-use-companion.exe"),
            install_dir,
            active_binary_name: "rdp-use-companion.exe".to_owned(),
        };
        let core = Arc::new(Mutex::new(rdp_use_companion::CompanionCore::new(
            1,
            Some(update_cfg),
        )));
        rdp_use_companion::win32::run_wts_dvc_server(core);
        ExitCode::SUCCESS
    }

    #[cfg(not(windows))]
    {
        println!(
            "rdp-use-companion {} ({}/{}) — WTS DVC server runs on Windows guests; library core is active in host tests",
            COMPANION_VERSION,
            std::env::consts::OS,
            std::env::consts::ARCH
        );
        ExitCode::SUCCESS
    }
}
