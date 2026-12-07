# VeloProxy

轻量级、跨平台（第一版原生支持 Windows，后续支持 Linux / macOS）的 Rust 代理与端口转发软件，支持 **SOCKS5（TCP + UDP）**、**HTTP / HTTPS 代理**、**TCP / UDP 端口转发**、**用户名/密码验证**、**Windows 系统服务后台运行（含崩溃自动重启）**、**开机自启动** 以及 **点关闭自动缩小到系统托盘**。

## 功能特性

- **双协议代理 + UDP 转发**：
  - 完整实现 SOCKS5（RFC 1928 / RFC 1929），同时支持 **TCP CONNECT** 与 **UDP ASSOCIATE**（对应 goproxy `--udp-port 0 --udp`）。
  - 完整实现 HTTP/1.1 转发与 HTTPS `CONNECT` 隧道代理。
  - 支持 **独立端口模式（默认）** 与 **混合单端口模式**。
- **多规则端口转发（TCP / UDP / TCP+UDP）**：
  - 支持配置多条端口转发规则（如 `:12443 -> 192.168.253.9:443`、`:13389 -> 172.8.1.3:3389`），兼容 `:port` 简写格式。
  - 客户端内置 **一键导入 goproxy 命令 / `.bat` 脚本** 功能，可直接迁移原有 goproxy 配置。
- **身份验证**：支持用户名/密码鉴权（SOCKS5 RFC 1929 + HTTP `Proxy-Authorization: Basic`），采用常量时间比对防止时序攻击。
- **Windows 系统服务（`--daemon --forever` 原生替代）**：
  - 独立守护进程 `veloproxy-service.exe` 注册为 Windows 服务（`VeloProxyService`），支持开机自启、无需登录即可常驻后台，并配置 Windows SCM 异常 3 秒自动重启恢复策略。
- **轻量桌面客户端 & 托盘常驻**：
  - 纯 Rust 原生编写（`egui` / `eframe`），静态链接 CRT，无需额外运行库。
  - 点击窗口关闭按钮自动缩小到系统托盘；配置保存后后台服务 1 秒内热重载生效。

## 项目结构

```text
veloproxy/
├── crates/
│   ├── veloproxy-core/      # 跨平台异步核心引擎（SOCKS5 TCP/UDP、HTTP、TCP/UDP 端口转发、goproxy 导入）
│   ├── veloproxy-service/   # 后台服务与 CLI（Windows Service Control Manager 集成与崩溃自恢复）
│   └── veloproxy-gui/       # 桌面配置客户端（系统托盘 / 关闭缩托盘 / 服务管理 / 转发规则管理）
└── .github/workflows/       # CI 测试与 Windows Release 自动构建发布
```

## 快速使用（Windows）

前往 [Releases](https://github.com/wolfmarine2/veloproxy/releases) 下载 `veloproxy-vX.Y.Z-windows-x86_64.zip` 并解压到同一目录（包含 `veloproxy.exe` 与 `veloproxy-service.exe`）：

1. 双击运行 `veloproxy.exe`，点击 **「安装并启动系统服务（推荐）」**（弹出 UAC 时点击“是”）。
2. 配置 SOCKS5 / HTTP 代理监听地址、端口模式、UDP 转发开关与用户名/密码。
3. 在 **「端口转发规则」** 中添加转发条目，或展开 **「快速导入 goproxy 命令 / .bat 脚本」** 直接粘贴原有 goproxy 脚本一键导入。
4. 点击 **「保存并应用配置」**，后台服务在 1 秒内自动热重载。
5. 点击窗口关闭按钮即可缩小到系统托盘后台常驻。

## 配置文件示例（`config.toml`）

Windows 默认路径：`C:\ProgramData\VeloProxy\config.toml`

```toml
bind_addr = "0.0.0.0"
port_mode = "separate"
socks5_enabled = true
socks5_port = 7890
socks5_udp_enabled = true
http_enabled = true
http_port = 8080

[auth]
enabled = true
username = "admin"
password = "your_password"

[[forwards]]
enabled = true
name = "HTTPS 转发"
protocol = "tcp"
listen_addr = ":12443"
target_addr = "192.168.253.9:443"

[[forwards]]
enabled = true
name = "远程桌面 RDP"
protocol = "tcp"
listen_addr = ":13389"
target_addr = "172.8.1.3:3389"
```

## 路线图

- [x] v0.1：SOCKS5 + HTTP/HTTPS 代理、账密验证、独立/混合端口、Windows 服务 + 托盘 GUI + 开机自启
- [x] v0.2：SOCKS5 UDP ASSOCIATE 转发、TCP/UDP 多规则端口转发、Windows 服务崩溃自恢复、goproxy 命令一键导入
- [ ] v0.3：Linux (`systemd`) 与 macOS (`launchd`) 后台服务及开机自启集成

## License

[MIT](./LICENSE)
