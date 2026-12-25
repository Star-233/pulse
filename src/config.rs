use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

pub const CONFIG_FILE_NAME: &str = "config.toml";

const DEFAULT_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/148.0.0.0 Safari/537.36";

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Config {
    pub credentials: Credentials,
    #[serde(default)]
    pub network: Network,
    #[serde(default)]
    pub runtime: Runtime,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Credentials {
    pub user_id: String,
    pub password: String,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Network {
    #[serde(default = "default_wlanacip")]
    pub wlanacip: String,
    #[serde(default = "default_wlanacname")]
    pub wlanacname: String,
    #[serde(default = "default_mac")]
    pub mac: String,
    #[serde(default = "default_vlan")]
    pub vlan: String,
    #[serde(default = "default_base_url")]
    pub base_url: String,
    /// 可选：手动指定本机物理网卡 IPv4（留空则自动探测并跳过隧道网段）
    #[serde(default)]
    pub interface_ip: String,
    /// 自动探测本机 IP 时跳过的网段（避免选中 VNT / Clash TUN / 回环地址）
    #[serde(default = "default_ignore_cidrs")]
    pub ignore_cidrs: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Runtime {
    #[serde(default = "default_heartbeat_interval")]
    pub heartbeat_interval_secs: u64,
    #[serde(default = "default_timeout")]
    pub timeout_secs: u64,
    #[serde(default = "default_backoff_max")]
    pub backoff_max_secs: u64,
    #[serde(default = "default_user_agent")]
    pub user_agent: String,
}

fn default_wlanacip() -> String {
    "10.240.192.33".into()
}
fn default_wlanacname() -> String {
    "gxmzu".into()
}
fn default_mac() -> String {
    "00:00:00:00:00:00".into()
}
fn default_vlan() -> String {
    "0".into()
}
fn default_base_url() -> String {
    "https://aaa.gxmzu.edu.cn".into()
}
fn default_ignore_cidrs() -> Vec<String> {
    vec![
        "10.26.0.0/24".into(),
        "198.18.0.0/15".into(),
        "127.0.0.0/8".into(),
        "169.254.0.0/16".into(),
    ]
}
fn default_heartbeat_interval() -> u64 {
    5
}
fn default_timeout() -> u64 {
    10
}
fn default_backoff_max() -> u64 {
    60
}
fn default_user_agent() -> String {
    DEFAULT_USER_AGENT.into()
}

impl Default for Network {
    fn default() -> Self {
        Self {
            wlanacip: default_wlanacip(),
            wlanacname: default_wlanacname(),
            mac: default_mac(),
            vlan: default_vlan(),
            base_url: default_base_url(),
            interface_ip: String::new(),
            ignore_cidrs: default_ignore_cidrs(),
        }
    }
}

impl Default for Runtime {
    fn default() -> Self {
        Self {
            heartbeat_interval_secs: default_heartbeat_interval(),
            timeout_secs: default_timeout(),
            backoff_max_secs: default_backoff_max(),
            user_agent: default_user_agent(),
        }
    }
}

pub enum LoadError {
    Missing,
    EmptyCredentials,
    Invalid(String),
}

impl Config {
    pub fn config_path(exe_dir: &Path) -> PathBuf {
        exe_dir.join(CONFIG_FILE_NAME)
    }

    pub fn load(exe_dir: &Path) -> Result<Self, LoadError> {
        let path = Self::config_path(exe_dir);
        if !path.exists() {
            return Err(LoadError::Missing);
        }
        let content = fs::read_to_string(&path).map_err(|e| LoadError::Invalid(e.to_string()))?;
        let cfg: Config = toml::from_str(&content).map_err(|e| LoadError::Invalid(e.to_string()))?;
        if cfg.credentials.user_id.trim().is_empty() || cfg.credentials.password.is_empty() {
            return Err(LoadError::EmptyCredentials);
        }
        Ok(cfg)
    }

    pub fn write_template(exe_dir: &Path) -> Result<PathBuf, String> {
        let path = Self::config_path(exe_dir);
        let template = r#"# Pulse 配置文件（请勿分享，内含校园网账号密码）

[credentials]
user_id = ""
password = ""

[network]
wlanacip = "10.240.192.33"
wlanacname = "gxmzu"
mac = "00:00:00:00:00:00"
vlan = "0"
base_url = "https://aaa.gxmzu.edu.cn"
# 可选：手动指定物理网卡 IPv4（例如 "10.1.163.12"），留空则自动探测
interface_ip = ""
# 自动探测时跳过的虚拟网段（避免选中 VNT / Clash TUN / 回环）
ignore_cidrs = ["10.26.0.0/24", "198.18.0.0/15", "127.0.0.0/8", "169.254.0.0/16"]

[runtime]
# 心跳间隔（秒）
heartbeat_interval_secs = 5
# HTTP 请求超时（秒）
timeout_secs = 10
# 断线重连最大退避间隔（秒）
backoff_max_secs = 60
"#;
        fs::write(&path, template).map_err(|e| e.to_string())?;
        Ok(path)
    }
}
