#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod config;
mod logger;
mod net;
mod portal;
mod tray;
mod worker;

use std::path::PathBuf;

fn exe_paths() -> (PathBuf, PathBuf) {
    let exe_path = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("pulse.exe"));
    let exe_dir = exe_path
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."));
    (exe_path, exe_dir)
}

fn main() {
    let (exe_path, exe_dir) = exe_paths();
    logger::init(&exe_dir);

    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--check") {
        let cfg = config::Config::load(&exe_dir);
        let net_cfg = match &cfg {
            Ok(c) => c.network.clone(),
            Err(_) => config::Network::default(),
        };
        let ip_res = net::detect_ip(&net_cfg);
        let msg = format!(
            "check: config={} | ip={:?}",
            match &cfg {
                Ok(_) => "ok",
                Err(config::LoadError::Missing) => "missing",
                Err(config::LoadError::EmptyCredentials) => "empty_credentials",
                Err(config::LoadError::Invalid(_)) => "invalid",
            },
            ip_res
        );
        logger::info(&msg);
        println!("{}", msg);
        return;
    }

    if !tray::ensure_single_instance() {
        return;
    }

    logger::info(format!("Pulse 启动 | exe={}", exe_path.display()));
    let ctrl = worker::Controller::new();
    tray::run(exe_dir, exe_path, ctrl);
}
