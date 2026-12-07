# VeloProxy

轻量级、跨平台（第一版原生支持 Windows，后续支持 Linux / macOS）的 Rust 代理服务与桌面客户端，支持 **SOCKS5** 与 **HTTP / HTTPS** 代理、**用户名/密码身份验证**、**Windows 系统服务后台运行**、**开机自启动** 以及 **关闭自动最小化到系统托盘**。

## 功能特性

- **双协议支持**：完整实现 SOCKS5（RFC 1928 / RFC 1929）与 HTTP/1.1 + HTTPS `CONNECT` 隧道代理。
- **灵活端口模式**：
  - **独立端口模式（默认）**：SOCKS5（默认 `1080`）与 HTTP（默认 `8080`）分别监听，可单独开关。
  - **混合单端口模式**：单个端口（默认 `7890`）自动识别 SOCKS5 与 HTTP 请求。
- **身份验证**：支持用户名/密码鉴权（SOCKS5 RFC 1929 + HTTP `Proxy-Authorization: Basic`），采用常量时间比对防止时序攻击。
- **Windows 系统服务**：独立守护进程 `veloproxy-service.exe` 注册为 Windows 服务（`VeloProxyService`），无需登录即可后台运行，支持开机自启。
- **桌面客户端 & 托盘常驻**：
  - 纯 Rust 编写（`egui` / `eframe`），零 WebView 依赖，体积小、内存低。
  - 点击窗口关闭按钮自动缩小到系统托盘，托盘右键可打开界面、启停服务或完全退出。
  - 修改配置保存后，后台服务自动在 1 秒内热重载生效，无需重新授权 UAC。

## 项目结构

```text
veloproxy/
├── crates/
│   ├── veloproxy-core/      # 跨平台异步代理核心引擎（SOCKS5 / HTTP / 鉴权 / 配置热重载）
│   ├── veloproxy-service/   # 后台服务与 CLI（Windows Service Control Manager 集成）
│   └── veloproxy-gui/       # 桌面配置客户端（系统托盘 / 关闭缩托盘 / 服务管理 / 开机自启）
└── .github/workflows/ci.yml # Windows / Linux / macOS 自动构建与测试
```

## 快速构建（Windows）

需要安装 [Rust 工具链](https://rustup.rs/)（推荐 1.80+）：

```powershell
cargo build --release
```

编译产物位于 `target\release\`：
- `veloproxy.exe`：桌面配置与托盘客户端
- `veloproxy-service.exe`：后台代理服务程序

> 请将 `veloproxy.exe` 与 `veloproxy-service.exe` 放在同一目录下使用。

## 使用说明

### 1. 图形界面（推荐）
直接双击运行 `veloproxy.exe`：
1. 点击 **「安装并启动系统服务（推荐）」**（弹出 UAC 提示时点击“是”），即可将代理注册为开机自启的 Windows 服务。
2. 按需配置监听地址（`127.0.0.1` 仅本机 / `0.0.0.0` 局域网）、端口模式（独立端口或混合端口）、用户名与密码。
3. 点击 **「保存并应用配置」**，服务自动热重载。
4. 点击窗口右上角关闭按钮，客户端会自动缩小到系统托盘继续常驻；右键托盘图标可随时打开主界面或完全退出。

### 2. 命令行管理服务
```powershell
# 安装为开机自启 Windows 服务（需管理员权限）
veloproxy-service.exe install

# 启动 / 停止 / 查询状态 / 卸载
veloproxy-service.exe start
veloproxy-service.exe stop
veloproxy-service.exe status
veloproxy-service.exe uninstall

# 或直接前台运行（跨平台通用，适用于调试及 Linux / macOS）
veloproxy-service.exe run
```

### 3. 配置文件路径
- **Windows**: `C:\ProgramData\VeloProxy\config.toml`（Windows 服务与客户端共享）
- **Linux**: `~/.config/veloproxy/config.toml`
- **macOS**: `~/Library/Application Support/VeloProxy/config.toml`

## 路线图

- [x] v0.1：SOCKS5 + HTTP/HTTPS 代理、账密验证、独立/混合端口、Windows 服务 + 托盘 GUI + 开机自启
- [ ] v0.2：Linux (`systemd`) 与 macOS (`launchd`) 后台服务及开机自启集成
- [ ] v0.3：多用户账号管理、IP 白名单与连接日志查看

## License

[MIT](./LICENSE)
