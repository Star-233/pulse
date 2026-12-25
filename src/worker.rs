use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use crate::config::{Config, LoadError};
use crate::logger;
use crate::net;
use crate::portal::{LoginOutcome, PortalClient};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnStatus {
    Connecting,
    Online,
    Reconnecting,
    ConfigMissing,
    Error,
}

#[derive(Debug, Clone)]
pub struct UiSnapshot {
    pub status: ConnStatus,
    pub ip: String,
    pub detail: String,
    pub last_ok: String,
}

impl Default for UiSnapshot {
    fn default() -> Self {
        Self {
            status: ConnStatus::Connecting,
            ip: String::new(),
            detail: "正在启动...".into(),
            last_ok: String::new(),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub enum Command {
    Reconnect,
    Quit,
}

pub struct Controller {
    state: Mutex<UiSnapshot>,
    cmd_queue: Mutex<VecDeque<Command>>,
    cvar: Condvar,
}

impl Controller {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(UiSnapshot::default()),
            cmd_queue: Mutex::new(VecDeque::new()),
            cvar: Condvar::new(),
        })
    }

    pub fn snapshot(&self) -> UiSnapshot {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn send(&self, cmd: Command) {
        let mut q = self.cmd_queue.lock().unwrap_or_else(|e| e.into_inner());
        q.push_back(cmd);
        drop(q);
        self.cvar.notify_all();
    }

    fn set_state<F>(&self, update: F, on_change: &impl Fn())
    where
        F: FnOnce(&mut UiSnapshot),
    {
        {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            update(&mut s);
        }
        on_change();
    }

    pub fn set_snapshot(&self, snap: UiSnapshot) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        *s = snap;
    }

    pub fn wait_cmd(&self, dur: Duration) -> Option<Command> {
        let mut q = self.cmd_queue.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(cmd) = q.pop_front() {
            return Some(cmd);
        }
        let (mut q, _) = self
            .cvar
            .wait_timeout_while(q, dur, |q| q.is_empty())
            .unwrap_or_else(|e| e.into_inner());
        q.pop_front()
    }
}

pub fn run(exe_dir: PathBuf, ctrl: Arc<Controller>, headless: bool, on_change: impl Fn()) {
    logger::info(if headless {
        "Pulse 后台守护线程已启动"
    } else {
        "Pulse 后台工作线程已启动"
    });
    let mut backoff_secs: u64 = 5;
    let mut first_missing_opened = false;

    loop {
        let cfg = match Config::load(&exe_dir) {
            Ok(c) => c,
            Err(LoadError::Missing) => {
                if !first_missing_opened {
                    first_missing_opened = true;
                    match Config::write_template(&exe_dir) {
                        Ok(path) => {
                            logger::warn(format!(
                                "未找到配置文件，已生成模板：{}",
                                path.display()
                            ));
                            #[cfg(windows)]
                            if !headless {
                                crate::tray::open_in_notepad(&path);
                            }
                        }
                        Err(e) => logger::error(format!("创建配置模板失败：{}", e)),
                    }
                }
                ctrl.set_state(
                    |s| {
                        s.status = ConnStatus::ConfigMissing;
                        s.detail = "请填写 config.toml 后点击「立即重连」".into();
                    },
                    &on_change,
                );
                match ctrl.wait_cmd(Duration::from_secs(300)) {
                    Some(Command::Quit) => break,
                    Some(Command::Reconnect) => {
                        backoff_secs = 5;
                        continue;
                    }
                    None => continue,
                }
            }
            Err(LoadError::EmptyCredentials) => {
                ctrl.set_state(
                    |s| {
                        s.status = ConnStatus::ConfigMissing;
                        s.detail = "config.toml 学号或密码为空".into();
                    },
                    &on_change,
                );
                match ctrl.wait_cmd(Duration::from_secs(300)) {
                    Some(Command::Quit) => break,
                    Some(Command::Reconnect) => {
                        backoff_secs = 5;
                        continue;
                    }
                    None => continue,
                }
            }
            Err(LoadError::Invalid(err)) => {
                logger::error(format!("配置文件解析失败：{}", err));
                ctrl.set_state(
                    |s| {
                        s.status = ConnStatus::Error;
                        s.detail = "config.toml 格式错误".into();
                    },
                    &on_change,
                );
                match ctrl.wait_cmd(Duration::from_secs(300)) {
                    Some(Command::Quit) => break,
                    Some(Command::Reconnect) => {
                        backoff_secs = 5;
                        continue;
                    }
                    None => continue,
                }
            }
        };

        let max_backoff = cfg.runtime.backoff_max_secs.max(5);
        let hb_interval = Duration::from_secs(cfg.runtime.heartbeat_interval_secs.max(3));

        ctrl.set_state(
            |s| {
                s.status = if s.last_ok.is_empty() {
                    ConnStatus::Connecting
                } else {
                    ConnStatus::Reconnecting
                };
                s.detail = "正在探测物理网卡 IP...".into();
            },
            &on_change,
        );

        let ip = match net::detect_ip(&cfg.network) {
            Ok(ip) => ip,
            Err(e) => {
                logger::warn(format!("IP 探测失败：{}（{}s 后重试）", e, backoff_secs));
                ctrl.set_state(
                    |s| {
                        s.status = ConnStatus::Reconnecting;
                        s.detail = format!("未找到物理 IP，{}s 后重试", backoff_secs);
                    },
                    &on_change,
                );
                if wait_or_quit(&ctrl, Duration::from_secs(backoff_secs), &mut backoff_secs) {
                    break;
                }
                backoff_secs = (backoff_secs * 2).min(max_backoff);
                continue;
            }
        };

        let mut client = match PortalClient::new(cfg.runtime.timeout_secs) {
            Ok(c) => c,
            Err(e) => {
                logger::error(format!("创建 HTTP 客户端失败：{}", e));
                ctrl.set_state(
                    |s| {
                        s.status = ConnStatus::Error;
                        s.detail = "网络模块初始化失败".into();
                    },
                    &on_change,
                );
                if wait_or_quit(&ctrl, Duration::from_secs(backoff_secs), &mut backoff_secs) {
                    break;
                }
                backoff_secs = (backoff_secs * 2).min(max_backoff);
                continue;
            }
        };

        ctrl.set_state(
            |s| {
                s.ip = ip.clone();
                s.detail = format!("正在认证 ({})...", ip);
            },
            &on_change,
        );

        match client.login(&cfg, &ip) {
            Ok(outcome) => {
                let text = match outcome {
                    LoginOutcome::AlreadyOnline(uid) => format!("复用已登录会话 ({})", uid),
                    LoginOutcome::LoggedIn => "认证成功".to_string(),
                };
                let now = logger::short_time();
                logger::info(format!("{} | IP={}", text, ip));
                backoff_secs = 5;
                ctrl.set_state(
                    |s| {
                        s.status = ConnStatus::Online;
                        s.ip = ip.clone();
                        s.last_ok = now;
                        s.detail = text;
                    },
                    &on_change,
                );
            }
            Err(e) => {
                let is_cred_err = e.contains("账号或密码错误");
                logger::error(format!("认证失败：{} | IP={}", e, ip));
                ctrl.set_state(
                    |s| {
                        s.status = if is_cred_err {
                            ConnStatus::Error
                        } else {
                            ConnStatus::Reconnecting
                        };
                        s.ip = ip.clone();
                        s.detail = if is_cred_err {
                            "账号或密码错误（请修改配置）".into()
                        } else {
                            format!("认证失败，{}s 后重连", backoff_secs)
                        };
                    },
                    &on_change,
                );
                let sleep_dur = if is_cred_err {
                    Duration::from_secs(300)
                } else {
                    Duration::from_secs(backoff_secs)
                };
                if wait_or_quit(&ctrl, sleep_dur, &mut backoff_secs) {
                    break;
                }
                if !is_cred_err {
                    backoff_secs = (backoff_secs * 2).min(max_backoff);
                }
                continue;
            }
        }

        // 在线心跳循环
        let mut quit = false;
        loop {
            match ctrl.wait_cmd(hb_interval) {
                Some(Command::Quit) => {
                    quit = true;
                    break;
                }
                Some(Command::Reconnect) => {
                    logger::info("收到手动重连指令");
                    backoff_secs = 5;
                    break;
                }
                None => {}
            }

            // 如果物理网卡 IP 发生变化（如 DHCP 续租切换），自动重登
            if let Ok(curr_ip) = net::detect_ip(&cfg.network)
                && curr_ip != ip
            {
                logger::warn(format!("物理 IP 变化：{} -> {}，重新认证", ip, curr_ip));
                backoff_secs = 5;
                break;
            }

            match client.heartbeat(&cfg, &ip) {
                Ok(()) => {
                    let now = logger::short_time();
                    ctrl.set_state(
                        |s| {
                            s.status = ConnStatus::Online;
                            s.last_ok = now;
                            s.detail = "心跳正常".into();
                        },
                        &on_change,
                    );
                }
                Err(e) => {
                    logger::warn(format!("{}，触发自动重连", e));
                    ctrl.set_state(
                        |s| {
                            s.status = ConnStatus::Reconnecting;
                            s.detail = "心跳异常，正在重连...".into();
                        },
                        &on_change,
                    );
                    backoff_secs = 5;
                    break;
                }
            }
        }

        if quit {
            break;
        }
    }

    logger::info("Pulse 后台工作线程已退出");
}

fn wait_or_quit(ctrl: &Controller, dur: Duration, backoff_secs: &mut u64) -> bool {
    match ctrl.wait_cmd(dur) {
        Some(Command::Quit) => true,
        Some(Command::Reconnect) => {
            *backoff_secs = 5;
            false
        }
        None => false,
    }
}
