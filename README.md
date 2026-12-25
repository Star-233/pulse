# Pulse

轻量级校园网自动认证与保活工具。使用 Rust 编写，替代常驻浏览器认证标签页。

## 特性

- **极简体积与占用** — `release` 单文件约 **0.71 MB**，纯同步 `ureq` + Windows 原生 Schannel TLS + 纯 Win32 托盘，常驻私有内存约 **2 MB**
- **双模式无缝兼容**（单文件同时支持）：
  - **普通双击（单进程托盘模式）**：开箱即用，绿 / 黄 / 红圆点实时反映状态
  - **服务 + 托盘分离模式（`--daemon`）**：`pulse.exe --daemon` 以 `SYSTEM` 计划任务开机即启（**未登录桌面也能先打通校园网**）；登录后启动 `pulse.exe` 会自动附着到后台守护进程，以托盘监视器模式展示状态、发送「立即重连」，关闭托盘不影响后台继续保活
- **智能物理网卡 IP 探测** — 优先按 AC 网关路由探测出口，自动跳过 `tun0` / Wintun / VNT / Clash TUN / 回环及 `ignore_cidrs` 网段；也可手动指定 `interface_ip`
- **自动重连与 IP 变更检测** — 启动或心跳失败不闪退，按指数退避自动重登；物理 IP 变更自动重新认证；支持复用已登录会话的在线账号保活
- **防误触托盘与自动恢复** — 仅左键触发菜单项、单进程「退出」二次确认、`explorer.exe` 重启后自动恢复托盘图标
- **固定路径配置与轮转日志** — 始终读写程序同目录 `config.toml` 与 `pulse.log`（超过 512 KB 自动轮转至 `pulse.log.old`）

## 使用方式

### 方式一：日常桌面使用（最简单）
直接双击 `pulse.exe`。首次运行若无 `config.toml`，会自动在同目录生成模板并打开记事本；填好保存后右键托盘点「立即重连」即可。

### 方式二：无人值守开机即启 + 登录后托盘可见（推荐用于机房/宿舍挂机）
1. **后台守护（`SYSTEM` 计划任务，开机即启，未登录桌面也能认证）**：
   运行 `pulse.exe --daemon`，可配合每分钟巡检脚本防止异常退出。
2. **桌面托盘（`HKCU\...\Run\Pulse`，登录桌面后自动附着）**：
   直接勾选托盘菜单「开机自启托盘」即可；启动时会自动通过本地 `127.0.0.1` 环回 IPC 连接后台守护，显示实时绿点，关闭托盘不会断开网络。

## 配置（`config.toml`）

```toml
[credentials]
user_id = "你的学号"
password = "你的密码"

[network]
wlanacip = "10.240.192.33"
wlanacname = "gxmzu"
mac = "00:00:00:00:00:00"
vlan = "0"
base_url = "https://aaa.gxmzu.edu.cn"
interface_ip = ""
ignore_cidrs = ["10.26.0.0/24", "198.18.0.0/15", "127.0.0.0/8", "169.254.0.0/16"]

[runtime]
heartbeat_interval_secs = 5
timeout_secs = 10
backoff_max_secs = 60
```

> 校园网认证与心跳逻辑集中在 [src/portal.rs](src/portal.rs)。

## 命令行参数

- `pulse.exe` — 启动系统托盘（若同目录 `--daemon` 已运行则自动附着为监视器模式）
- `pulse.exe --daemon` — 无界面后台守护模式（启动本地 IPC 供托盘连接）
- `pulse.exe --check` — 自检配置、物理 IP 探测与后台守护状态
- `pulse.exe --status` — 查询当前 `--daemon` 实时状态

## 构建

```powershell
cargo build --release
```

产物位于 `target\release\pulse.exe`。
