#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod config;
mod ipc;
mod logger;
mod net;
mod portal;
mod tray;
mod worker;

use std::path::PathBuf;
use tray::TrayMode;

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
        let daemon = ipc::query_daemon_status(&exe_dir).is_some();
        let msg = format!(
            "check: config={} | ip={:?} | daemon={}",
            match &cfg {
                Ok(_) => "ok",
                Err(config::LoadError::Missing) => "missing",
                Err(config::LoadError::EmptyCredentials) => "empty_credentials",
                Err(config::LoadError::Invalid(_)) => "invalid",
            },
            ip_res,
            daemon
        );
        logger::info(&msg);
        println!("{}", msg);
        return;
    }

    if args.iter().any(|a| a == "--status") {
        match ipc::query_daemon_status(&exe_dir) {
            Some(s) => println!(
                "daemon=online status={:?} ip={} last_ok={} detail={}",
                s.status, s.ip, s.last_ok, s.detail
            ),
            None => println!("daemon=offline"),
        }
        return;
    }

    // 后台守护模式（适合 SYSTEM 计划任务 / 开机未登录保活）
    if args.iter().any(|a| a == "--daemon") {
        if !tray::ensure_daemon_single_instance() {
            return;
        }
        logger::info(format!("Pulse 后台守护启动 | exe={}", exe_path.display()));
        let ctrl = worker::Controller::new();
        if let Err(e) = ipc::start_daemon_server(&exe_dir, std::sync::Arc::clone(&ctrl)) {
            logger::warn(e);
        }
        worker::run(exe_dir.clone(), ctrl, true, || {});
        ipc::remove_daemon_info(&exe_dir);
        return;
    }

    // 桌面托盘模式：自动检测是否已有 --daemon 在运行
    if !tray::ensure_tray_single_instance() {
        return;
    }

    let ctrl = worker::Controller::new();
    let mode = if let Some(snap) = ipc::query_daemon_status(&exe_dir) {
        logger::info("检测到后台守护进程，托盘进入监视模式");
        ctrl.set_snapshot(snap);
        TrayMode::Monitor
    } else {
        logger::info(format!("Pulse 启动（单进程托盘模式） | exe={}", exe_path.display()));
        TrayMode::Standalone
    };

    tray::run(mode, exe_dir, exe_path, ctrl);
}
