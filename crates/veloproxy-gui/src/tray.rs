use anyhow::Result;
use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    ShowWindow,
    StartService,
    StopService,
    Quit,
}

pub struct TrayController {
    _tray_icon: TrayIcon,
    id_show: MenuId,
    id_start: MenuId,
    id_stop: MenuId,
    id_quit: MenuId,
}

impl TrayController {
    pub fn new() -> Result<Self> {
        let menu = Menu::new();
        let item_show = MenuItem::new("打开 VeloProxy 主界面", true, None);
        let item_start = MenuItem::new("启动代理服务", true, None);
        let item_stop = MenuItem::new("停止代理服务", true, None);
        let item_quit = MenuItem::new("完全退出客户端", true, None);

        let id_show = item_show.id().clone();
        let id_start = item_start.id().clone();
        let id_stop = item_stop.id().clone();
        let id_quit = item_quit.id().clone();

        menu.append(&item_show)?;
        menu.append(&PredefinedMenuItem::separator())?;
        menu.append(&item_start)?;
        menu.append(&item_stop)?;
        menu.append(&PredefinedMenuItem::separator())?;
        menu.append(&item_quit)?;

        let icon = build_embedded_icon()?;
        let tray_icon = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip("VeloProxy - SOCKS5 & HTTP 代理")
            .with_icon(icon)
            .build()?;

        Ok(Self {
            _tray_icon: tray_icon,
            id_show,
            id_start,
            id_stop,
            id_quit,
        })
    }

    pub fn poll_action(&self) -> Option<TrayAction> {
        if let Ok(event) = MenuEvent::receiver().try_recv() {
            if event.id == self.id_show {
                return Some(TrayAction::ShowWindow);
            }
            if event.id == self.id_start {
                return Some(TrayAction::StartService);
            }
            if event.id == self.id_stop {
                return Some(TrayAction::StopService);
            }
            if event.id == self.id_quit {
                return Some(TrayAction::Quit);
            }
        }

        if let Ok(event) = TrayIconEvent::receiver().try_recv() {
            match event {
                TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                }
                | TrayIconEvent::DoubleClick {
                    button: MouseButton::Left,
                    ..
                } => {
                    return Some(TrayAction::ShowWindow);
                }
                _ => {}
            }
        }

        None
    }
}

/// Generate a crisp 32x32 RGBA badge icon with a stylized "V" emblem.
fn build_embedded_icon() -> Result<Icon> {
    const SIZE: usize = 32;
    let mut rgba = vec![0u8; SIZE * SIZE * 4];

    for y in 0..SIZE {
        for x in 0..SIZE {
            let idx = (y * SIZE + x) * 4;
            let dx = x as f32 - 15.5;
            let dy = y as f32 - 15.5;
            let dist = (dx * dx + dy * dy).sqrt();

            if dist <= 14.5 {
                // Deep slate-blue circular badge
                let mut r = 24u8;
                let mut g = 119u8;
                let mut b = 242u8;

                // Stylized "V" strokes in bright white
                let fx = x as f32;
                let fy = y as f32;
                let in_y = (8.0..=23.5).contains(&fy);
                let left_arm = ((fx - (9.0 + (fy - 8.0) * 0.43)).abs() < 2.2) && in_y;
                let right_arm = ((fx - (23.0 - (fy - 8.0) * 0.43)).abs() < 2.2) && in_y;

                if left_arm || right_arm {
                    r = 255;
                    g = 255;
                    b = 255;
                }

                rgba[idx] = r;
                rgba[idx + 1] = g;
                rgba[idx + 2] = b;
                rgba[idx + 3] = 255;
            }
        }
    }

    Ok(Icon::from_rgba(rgba, SIZE as u32, SIZE as u32)?)
}
