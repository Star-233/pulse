use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use crate::logger;
use crate::worker::{Command, ConnStatus, Controller, UiSnapshot};

pub const DAEMON_INFO_FILE: &str = "pulse.daemon";

pub fn daemon_info_path(exe_dir: &Path) -> PathBuf {
    exe_dir.join(DAEMON_INFO_FILE)
}

fn encode_status(s: ConnStatus) -> &'static str {
    match s {
        ConnStatus::Connecting => "connecting",
        ConnStatus::Online => "online",
        ConnStatus::Reconnecting => "reconnecting",
        ConnStatus::ConfigMissing => "config_missing",
        ConnStatus::Error => "error",
    }
}

fn decode_status(s: &str) -> ConnStatus {
    match s {
        "online" => ConnStatus::Online,
        "reconnecting" => ConnStatus::Reconnecting,
        "config_missing" => ConnStatus::ConfigMissing,
        "error" => ConnStatus::Error,
        _ => ConnStatus::Connecting,
    }
}

fn sanitize_field(s: &str) -> String {
    s.replace(['|', '\r', '\n'], " ")
}

fn format_snapshot_line(snap: &UiSnapshot) -> String {
    format!(
        "{}|{}|{}|{}\n",
        encode_status(snap.status),
        sanitize_field(&snap.ip),
        sanitize_field(&snap.last_ok),
        sanitize_field(&snap.detail)
    )
}

pub fn parse_snapshot_line(line: &str) -> Option<UiSnapshot> {
    let trimmed = line.trim_end_matches(['\r', '\n']);
    let mut parts = trimmed.splitn(4, '|');
    let status = decode_status(parts.next()?);
    let ip = parts.next()?.to_string();
    let last_ok = parts.next()?.to_string();
    let detail = parts.next()?.to_string();
    Some(UiSnapshot {
        status,
        ip,
        last_ok,
        detail,
    })
}

/// 后台守护模式启动本地 127.0.0.1 环回 IPC 服务，供桌面托盘跨 Session 读取状态与发送重连指令
pub fn start_daemon_server(exe_dir: &Path, ctrl: Arc<Controller>) -> Result<u16, String> {
    let listener = TcpListener::bind("127.0.0.1:0")
        .map_err(|e| format!("绑定本地 IPC 端口失败：{}", e))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("获取 IPC 端口失败：{}", e))?
        .port();

    let info_path = daemon_info_path(exe_dir);
    let content = format!("pid={}\nport={}\n", std::process::id(), port);
    fs::write(&info_path, content).map_err(|e| format!("写入 {} 失败：{}", DAEMON_INFO_FILE, e))?;

    logger::info(format!("后台 IPC 已监听 127.0.0.1:{}", port));

    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let ctrl = Arc::clone(&ctrl);
            handle_client(stream, &ctrl);
        }
    });

    Ok(port)
}

fn handle_client(mut stream: TcpStream, ctrl: &Controller) {
    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
    let mut line = String::new();
    let read_ok = {
        let mut reader = BufReader::new(&stream);
        reader.read_line(&mut line).is_ok()
    };
    if !read_ok {
        return;
    }
    match line.trim() {
        "STATUS" => {
            let snap = ctrl.snapshot();
            let resp = format_snapshot_line(&snap);
            let _ = stream.write_all(resp.as_bytes());
        }
        "RECONNECT" => {
            logger::info("收到托盘发来的立即重连指令");
            ctrl.send(Command::Reconnect);
            let _ = stream.write_all(b"OK\n");
        }
        "SHUTDOWN" => {
            logger::info("收到托盘发来的彻底退出指令");
            ctrl.send(Command::Quit);
            let _ = stream.write_all(b"OK\n");
        }
        _ => {
            let _ = stream.write_all(b"ERR\n");
        }
    }
}

pub fn read_daemon_port(exe_dir: &Path) -> Option<u16> {
    let content = fs::read_to_string(daemon_info_path(exe_dir)).ok()?;
    for line in content.lines() {
        if let Some(rest) = line.strip_prefix("port=") {
            return rest.trim().parse::<u16>().ok();
        }
    }
    None
}

fn request_daemon(port: u16, cmd: &str) -> Result<String, String> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(350))
        .map_err(|e| e.to_string())?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
    stream
        .write_all(cmd.as_bytes())
        .map_err(|e| e.to_string())?;
    let mut resp = String::new();
    let mut reader = BufReader::new(stream);
    reader.read_line(&mut resp).map_err(|e| e.to_string())?;
    Ok(resp)
}

pub fn query_daemon_status(exe_dir: &Path) -> Option<UiSnapshot> {
    let port = read_daemon_port(exe_dir)?;
    let resp = request_daemon(port, "STATUS\n").ok()?;
    parse_snapshot_line(&resp)
}

pub fn send_daemon_reconnect(exe_dir: &Path) -> Result<(), String> {
    let port = read_daemon_port(exe_dir).ok_or_else(|| "未找到后台守护进程端口信息".to_string())?;
    let resp = request_daemon(port, "RECONNECT\n")?;
    if resp.trim() == "OK" {
        Ok(())
    } else {
        Err(format!("后台响应异常：{}", resp.trim()))
    }
}

pub fn send_daemon_shutdown(exe_dir: &Path) -> Result<(), String> {
    let port = read_daemon_port(exe_dir).ok_or_else(|| "未找到后台守护进程端口信息".to_string())?;
    let resp = request_daemon(port, "SHUTDOWN\n")?;
    if resp.trim() == "OK" {
        Ok(())
    } else {
        Err(format!("后台响应异常：{}", resp.trim()))
    }
}

pub fn remove_daemon_info(exe_dir: &Path) {
    let _ = fs::remove_file(daemon_info_path(exe_dir));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_snapshot_wire_format() {
        let orig = UiSnapshot {
            status: ConnStatus::Online,
            ip: "10.1.163.12".into(),
            last_ok: "13:59:10".into(),
            detail: "心跳正常".into(),
        };
        let wire = format_snapshot_line(&orig);
        let parsed = parse_snapshot_line(&wire).expect("parse ok");
        assert_eq!(parsed.status, orig.status);
        assert_eq!(parsed.ip, orig.ip);
        assert_eq!(parsed.last_ok, orig.last_ok);
        assert_eq!(parsed.detail, orig.detail);
    }
}
