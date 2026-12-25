# Pulse

轻量级校园网自动认证与托盘保活工具。使用 Rust 编写，替代常驻浏览器认证标签页。

## 特性

- **极简体积与占用** — `release` 可执行文件约 **0.69 MB**，使用纯同步 `ureq` + Windows 原生 Schannel TLS + 纯 Win32 托盘，常驻私有内存约 **1.7 MB**
- **无控制台窗口 + 系统托盘** — 绿 / 黄 / 红圆点图标实时反映在线、重连中、异常/待配置状态；支持 `explorer.exe` 重启后自动恢复托盘图标
- **单实例保护** — 重复启动会提示已在托盘运行
- **智能物理网卡 IP 探测** — 优先按 AC 网关路由探测出口，并自动跳过 `tun0` / Wintun / VNT / Clash TUN 等虚拟网卡和 `ignore_cidrs` 网段；也可在配置中手动指定 `interface_ip`
- **自动重连与 IP 变更检测** — 启动或心跳失败不会闪退，采用指数退避自动重登；检测到物理 IP 变化时自动重新认证
- **固定路径配置与轮转日志** — 始终读取程序同目录的 `config.toml`（不受工作目录影响），日志写入同目录 `pulse.log`（超过 512 KB 自动轮转至 `pulse.log.old`）
- **一键开机自启** — 托盘右键菜单可开关 `HKCU\...\Run\Pulse`

## 配置（`config.toml`）

首次运行若未找到 `config.toml`，程序会自动在同目录生成模板并打开记事本；填好后保存，右键托盘点击「立即重连」即可。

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

> 说明：现有校园网请求与心跳逻辑集中隔离在 [src/portal.rs](src/portal.rs)，后续抓包调整协议时只需修改该文件。

## 托盘菜单

- **状态 / 最后心跳**（只读展示）
- **立即重连**
- **编辑配置 (`config.toml`)**
- **打开日志 (`pulse.log`)**
- **开机自启**（勾选开关）
- **退出**

## 命令行自检

```powershell
.\pulse.exe --check
```

仅执行一次配置加载与物理 IP 探测，并把结果写入 `pulse.log`。

## 构建

```powershell
cargo build --release
```

产物位于 `target\release\pulse.exe`。
