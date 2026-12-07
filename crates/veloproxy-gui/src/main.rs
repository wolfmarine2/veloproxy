#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod autostart;
mod service_ctl;
mod tray;

use app::VeloProxyApp;
use eframe::egui;
use std::sync::Arc;

fn main() -> eframe::Result<()> {
    let start_minimized = std::env::args().any(|arg| arg == "--minimized");

    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("VeloProxy")
            .with_inner_size([640.0, 720.0])
            .with_min_inner_size([540.0, 520.0]),
        ..Default::default()
    };

    eframe::run_native(
        "VeloProxy",
        native_options,
        Box::new(move |cc| {
            configure_cjk_fonts(&cc.egui_ctx);
            Ok(Box::new(VeloProxyApp::new(start_minimized)))
        }),
    )
}

/// Load a system CJK font as fallback so Chinese UI text renders crisply
/// without bundling a large font file into the binary.
fn configure_cjk_fonts(ctx: &egui::Context) {
    let candidates: &[&str] = &[
        // Windows
        r"C:\Windows\Fonts\msyh.ttc",
        r"C:\Windows\Fonts\msyh.ttf",
        r"C:\Windows\Fonts\simhei.ttf",
        // macOS
        "/System/Library/Fonts/PingFang.ttc",
        "/System/Library/Fonts/STHeiti Light.ttc",
        // Linux
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc",
    ];

    for path in candidates {
        if let Ok(bytes) = std::fs::read(path) {
            let mut fonts = egui::FontDefinitions::default();
            fonts.font_data.insert(
                "system_cjk".to_owned(),
                Arc::new(egui::FontData::from_owned(bytes)),
            );
            if let Some(prop) = fonts.families.get_mut(&egui::FontFamily::Proportional) {
                prop.push("system_cjk".to_owned());
            }
            if let Some(mono) = fonts.families.get_mut(&egui::FontFamily::Monospace) {
                mono.push("system_cjk".to_owned());
            }
            ctx.set_fonts(fonts);
            break;
        }
    }
}
