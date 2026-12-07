use crate::autostart;
use crate::service_ctl::{self, ServiceSnapshot, ServiceStateView};
use crate::tray::{TrayAction, TrayController};
use eframe::egui;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use veloproxy_core::{AppConfig, PortMode, RuntimeStatus};

pub struct VeloProxyApp {
    config_path: PathBuf,
    status_path: PathBuf,
    config: AppConfig,
    socks5_port_str: String,
    http_port_str: String,
    mixed_port_str: String,
    show_password: bool,
    service: ServiceSnapshot,
    gui_autostart: bool,
    runtime_status: Option<RuntimeStatus>,
    last_refresh: Instant,
    feedback: Option<(String, bool)>,
    tray: Option<TrayController>,
    really_quit: bool,
    initial_hide_pending: bool,
}

impl VeloProxyApp {
    pub fn new(start_minimized: bool) -> Self {
        let config_path = AppConfig::default_config_path();
        let status_path = AppConfig::default_status_path();
        let config = AppConfig::load_or_default(&config_path);
        let socks5_port_str = config.socks5_port.to_string();
        let http_port_str = config.http_port.to_string();
        let mixed_port_str = config.mixed_port.to_string();
        let service = service_ctl::query_service();
        let gui_autostart = autostart::is_gui_autostart_enabled();
        let runtime_status = RuntimeStatus::load_from(&status_path);
        let tray = TrayController::new().ok();

        let initial_hide_pending = start_minimized || config.start_minimized;

        Self {
            config_path,
            status_path,
            config,
            socks5_port_str,
            http_port_str,
            mixed_port_str,
            show_password: false,
            service,
            gui_autostart,
            runtime_status,
            last_refresh: Instant::now(),
            feedback: None,
            tray,
            really_quit: false,
            initial_hide_pending,
        }
    }

    fn set_ok(&mut self, msg: impl Into<String>) {
        self.feedback = Some((msg.into(), false));
    }

    fn set_err(&mut self, msg: impl Into<String>) {
        self.feedback = Some((msg.into(), true));
    }

    fn refresh_status(&mut self) {
        self.service = service_ctl::query_service();
        self.runtime_status = RuntimeStatus::load_from(&self.status_path);
        self.last_refresh = Instant::now();
    }

    fn save_config(&mut self) {
        match self.socks5_port_str.trim().parse::<u16>() {
            Ok(p) => self.config.socks5_port = p,
            Err(_) => {
                self.set_err("SOCKS5 端口必须是 1~65535 的整数");
                return;
            }
        }
        match self.http_port_str.trim().parse::<u16>() {
            Ok(p) => self.config.http_port = p,
            Err(_) => {
                self.set_err("HTTP 端口必须是 1~65535 的整数");
                return;
            }
        }
        match self.mixed_port_str.trim().parse::<u16>() {
            Ok(p) => self.config.mixed_port = p,
            Err(_) => {
                self.set_err("混合端口必须是 1~65535 的整数");
                return;
            }
        }

        if let Err(e) = self.config.validate() {
            self.set_err(format!("配置校验失败: {e}"));
            return;
        }

        match self.config.save_to(&self.config_path) {
            Ok(()) => {
                self.set_ok("配置已保存！后台服务将在 1 秒内自动热重载生效。");
            }
            Err(e) => {
                self.set_err(format!("保存配置失败: {e}"));
            }
        }
    }

    fn handle_tray_events(&mut self, ctx: &egui::Context) {
        let mut actions = Vec::new();
        if let Some(tray) = &self.tray {
            while let Some(action) = tray.poll_action() {
                actions.push(action);
            }
        }

        for action in actions {
            match action {
                TrayAction::ShowWindow => {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                }
                TrayAction::StartService => match service_ctl::start_service() {
                    Ok(()) => self.set_ok("已请求启动 VeloProxy 服务"),
                    Err(e) => self.set_err(format!("启动服务失败: {e}")),
                },
                TrayAction::StopService => match service_ctl::stop_service() {
                    Ok(()) => self.set_ok("已请求停止 VeloProxy 服务"),
                    Err(e) => self.set_err(format!("停止服务失败: {e}")),
                },
                TrayAction::Quit => {
                    self.really_quit = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }
    }
}

impl eframe::App for VeloProxyApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.initial_hide_pending && self.tray.is_some() {
            self.initial_hide_pending = false;
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        }

        // Intercept window close -> minimize to system tray
        if ctx.input(|i| i.viewport().close_requested())
            && !self.really_quit
            && self.config.minimize_to_tray_on_close
            && self.tray.is_some()
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        }

        self.handle_tray_events(ctx);

        if self.last_refresh.elapsed() >= Duration::from_millis(1500) {
            self.refresh_status();
        }

        // Keep polling tray clicks even when hidden
        ctx.request_repaint_after(Duration::from_millis(200));

        egui::CentralPanel::default().show(ctx, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                self.render_header(ui);
                ui.add_space(10.0);
                self.render_service_section(ui);
                ui.add_space(10.0);
                self.render_proxy_config_section(ui);
                ui.add_space(10.0);
                self.render_runtime_stats_section(ui);

                if let Some((msg, is_err)) = &self.feedback {
                    ui.add_space(8.0);
                    let color = if *is_err {
                        egui::Color32::from_rgb(220, 60, 60)
                    } else {
                        egui::Color32::from_rgb(35, 160, 90)
                    };
                    ui.colored_label(color, msg);
                }
            });
        });
    }
}

impl VeloProxyApp {
    fn render_header(&self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.heading("VeloProxy");
            ui.label(egui::RichText::new("v0.1.0").weak());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let (text, color) = match self.service.state {
                    ServiceStateView::Running => ("● 服务运行中", egui::Color32::from_rgb(34, 177, 76)),
                    ServiceStateView::Stopped => ("● 服务已停止", egui::Color32::from_rgb(210, 120, 30)),
                    ServiceStateView::Pending => ("● 状态切换中", egui::Color32::from_rgb(60, 140, 230)),
                    ServiceStateView::NotInstalled => ("● 服务未安装", egui::Color32::GRAY),
                    ServiceStateView::Unsupported => ("● 仅配置模式", egui::Color32::GRAY),
                };
                ui.colored_label(color, egui::RichText::new(text).strong());
            });
        });
        ui.label(
            egui::RichText::new("轻量级跨平台 SOCKS5 / HTTP 代理服务（支持账密验证、系统服务与托盘常驻）")
                .small()
                .weak(),
        );
    }

    fn render_service_section(&mut self, ui: &mut egui::Ui) {
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(egui::RichText::new("Windows 系统服务与自启动").strong());
            ui.add_space(4.0);

            ui.horizontal_wrapped(|ui| match self.service.state {
                ServiceStateView::NotInstalled => {
                    if ui.button("安装并启动系统服务（推荐）").clicked() {
                        match service_ctl::install_and_start_service(true) {
                            Ok(()) => self.set_ok("已请求安装并启动 VeloProxyService（开机自启）"),
                            Err(e) => self.set_err(format!("{e}")),
                        }
                    }
                }
                ServiceStateView::Stopped => {
                    if ui.button("启动服务").clicked() {
                        match service_ctl::start_service() {
                            Ok(()) => self.set_ok("已请求启动服务"),
                            Err(e) => self.set_err(format!("{e}")),
                        }
                    }
                    if ui.button("卸载服务").clicked() {
                        match service_ctl::uninstall_service() {
                            Ok(()) => self.set_ok("已请求卸载服务"),
                            Err(e) => self.set_err(format!("{e}")),
                        }
                    }
                }
                ServiceStateView::Running | ServiceStateView::Pending => {
                    if ui.button("停止服务").clicked() {
                        match service_ctl::stop_service() {
                            Ok(()) => self.set_ok("已请求停止服务"),
                            Err(e) => self.set_err(format!("{e}")),
                        }
                    }
                    if ui.button("卸载服务").clicked() {
                        match service_ctl::uninstall_service() {
                            Ok(()) => self.set_ok("已请求卸载服务"),
                            Err(e) => self.set_err(format!("{e}")),
                        }
                    }
                }
                ServiceStateView::Unsupported => {
                    ui.label("当前非 Windows 系统，可通过命令行运行 veloproxy-service。");
                }
            });

            ui.add_space(6.0);
            if matches!(
                self.service.state,
                ServiceStateView::Running | ServiceStateView::Stopped | ServiceStateView::Pending
            ) {
                let mut svc_auto = self.service.auto_start;
                if ui
                    .checkbox(&mut svc_auto, "系统服务开机自启动（无需登录即可后台运行代理）")
                    .changed()
                {
                    match service_ctl::set_service_autostart(svc_auto) {
                        Ok(()) => {
                            self.service.auto_start = svc_auto;
                            self.set_ok("已更新系统服务开机自启设置");
                        }
                        Err(e) => self.set_err(format!("更新服务自启失败: {e}")),
                    }
                }
            }

            let mut gui_auto = self.gui_autostart;
            if ui
                .checkbox(&mut gui_auto, "登录 Windows 时自动启动托盘客户端（静默最小化）")
                .changed()
            {
                match autostart::set_gui_autostart(gui_auto) {
                    Ok(()) => {
                        self.gui_autostart = gui_auto;
                        self.set_ok("已更新客户端开机自启设置");
                    }
                    Err(e) => self.set_err(format!("{e}")),
                }
            }
        });
    }

    fn render_proxy_config_section(&mut self, ui: &mut egui::Ui) {
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(egui::RichText::new("代理监听与身份验证配置").strong());
            ui.add_space(6.0);

            ui.horizontal(|ui| {
                ui.label("监听地址:");
                ui.add(egui::TextEdit::singleline(&mut self.config.bind_addr).desired_width(130.0));
                if ui.small_button("仅本机 (127.0.0.1)").clicked() {
                    self.config.bind_addr = "127.0.0.1".into();
                }
                if ui.small_button("局域网 (0.0.0.0)").clicked() {
                    self.config.bind_addr = "0.0.0.0".into();
                }
            });

            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label("端口模式:");
                ui.radio_value(&mut self.config.port_mode, PortMode::Separate, "独立端口（默认）");
                ui.radio_value(&mut self.config.port_mode, PortMode::Mixed, "混合单端口（SOCKS5 + HTTP）");
            });

            ui.add_space(4.0);
            match self.config.port_mode {
                PortMode::Separate => {
                    ui.horizontal(|ui| {
                        ui.checkbox(&mut self.config.socks5_enabled, "启用 SOCKS5 代理，端口:");
                        ui.add_enabled(
                            self.config.socks5_enabled,
                            egui::TextEdit::singleline(&mut self.socks5_port_str).desired_width(70.0),
                        );
                    });
                    ui.horizontal(|ui| {
                        ui.checkbox(&mut self.config.http_enabled, "启用 HTTP/HTTPS 代理，端口:");
                        ui.add_enabled(
                            self.config.http_enabled,
                            egui::TextEdit::singleline(&mut self.http_port_str).desired_width(70.0),
                        );
                    });
                }
                PortMode::Mixed => {
                    ui.horizontal(|ui| {
                        ui.label("混合端口（自动识别 SOCKS5 与 HTTP）:");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.mixed_port_str).desired_width(70.0),
                        );
                    });
                }
            }

            ui.separator();
            ui.checkbox(&mut self.config.auth.enabled, "启用用户名 / 密码身份验证");
            if self.config.auth.enabled {
                ui.horizontal(|ui| {
                    ui.label("用户名:");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.config.auth.username)
                            .desired_width(160.0),
                    );
                });
                ui.horizontal(|ui| {
                    ui.label("密  码:");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.config.auth.password)
                            .password(!self.show_password)
                            .desired_width(160.0),
                    );
                    ui.checkbox(&mut self.show_password, "显示");
                });
            }

            ui.separator();
            ui.checkbox(
                &mut self.config.minimize_to_tray_on_close,
                "点击窗口关闭按钮时自动缩小到系统托盘（不退出）",
            );

            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if ui
                    .button(egui::RichText::new("保存并应用配置").strong())
                    .clicked()
                {
                    self.save_config();
                }
                if ui.button("最小化到托盘").clicked() && self.tray.is_some() {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Visible(false));
                }
            });
        });
    }

    fn render_runtime_stats_section(&self, ui: &mut egui::Ui) {
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(egui::RichText::new("运行状态").strong());
            ui.add_space(4.0);

            if let Some(st) = &self.runtime_status {
                if st.running {
                    ui.label(format!("当前监听: {}", st.endpoints.join("   |   ")));
                    ui.label(format!(
                        "活跃连接: {}   |   累计连接: {}   |   鉴权失败: {}",
                        st.active_connections, st.total_connections, st.auth_failures
                    ));
                    ui.label(format!(
                        "流量统计: ↑ {}   /   ↓ {}",
                        format_bytes(st.bytes_sent),
                        format_bytes(st.bytes_received)
                    ));
                } else {
                    ui.label("代理服务当前未运行。");
                }
                if let Some(err) = &st.last_error {
                    ui.colored_label(egui::Color32::from_rgb(220, 60, 60), format!("最近错误: {err}"));
                }
            } else {
                ui.label("尚未获取到服务运行状态。");
            }

            ui.add_space(4.0);
            ui.label(
                egui::RichText::new(format!("配置文件: {}", self.config_path.display()))
                    .small()
                    .weak(),
            );
        });
    }
}

fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.2} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}
