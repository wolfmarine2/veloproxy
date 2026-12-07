use anyhow::Result;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub enum ServiceStateView {
    NotInstalled,
    Stopped,
    Running,
    Pending,
    Unsupported,
}

#[derive(Debug, Clone, Copy)]
pub struct ServiceSnapshot {
    pub state: ServiceStateView,
    pub auto_start: bool,
}

impl Default for ServiceSnapshot {
    fn default() -> Self {
        Self {
            state: ServiceStateView::NotInstalled,
            auto_start: false,
        }
    }
}

/// Query Windows Service status and startup type (no Administrator privileges required).
pub fn query_service() -> ServiceSnapshot {
    #[cfg(windows)]
    {
        use windows_service::service::{ServiceAccess, ServiceStartType, ServiceState};
        use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};

        const SERVICE_NAME: &str = "VeloProxyService";

        let Ok(manager) =
            ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
        else {
            return ServiceSnapshot {
                state: ServiceStateView::NotInstalled,
                auto_start: false,
            };
        };

        let Ok(service) = manager.open_service(
            SERVICE_NAME,
            ServiceAccess::QUERY_STATUS | ServiceAccess::QUERY_CONFIG,
        ) else {
            return ServiceSnapshot {
                state: ServiceStateView::NotInstalled,
                auto_start: false,
            };
        };

        let state = match service.query_status() {
            Ok(st) => match st.current_state {
                ServiceState::Running => ServiceStateView::Running,
                ServiceState::Stopped => ServiceStateView::Stopped,
                _ => ServiceStateView::Pending,
            },
            Err(_) => ServiceStateView::Stopped,
        };

        let auto_start = service
            .query_config()
            .map(|c| c.start_type == ServiceStartType::AutoStart)
            .unwrap_or(false);

        ServiceSnapshot { state, auto_start }
    }

    #[cfg(not(windows))]
    {
        ServiceSnapshot {
            state: ServiceStateView::Unsupported,
            auto_start: false,
        }
    }
}

pub fn install_and_start_service(auto_start: bool) -> Result<()> {
    #[cfg(windows)]
    {
        let args = if auto_start {
            "install"
        } else {
            "install --manual"
        };
        run_service_cli_elevated(args)?;
        std::thread::sleep(std::time::Duration::from_millis(600));
        run_service_cli_elevated("start")
    }

    #[cfg(not(windows))]
    {
        let _ = auto_start;
        anyhow::bail!("系统服务管理当前仅支持 Windows")
    }
}

pub fn uninstall_service() -> Result<()> {
    #[cfg(windows)]
    {
        run_service_cli_elevated("uninstall")
    }
    #[cfg(not(windows))]
    {
        anyhow::bail!("系统服务管理当前仅支持 Windows")
    }
}

pub fn start_service() -> Result<()> {
    #[cfg(windows)]
    {
        run_service_cli_elevated("start")
    }
    #[cfg(not(windows))]
    {
        anyhow::bail!("系统服务管理当前仅支持 Windows")
    }
}

pub fn stop_service() -> Result<()> {
    #[cfg(windows)]
    {
        run_service_cli_elevated("stop")
    }
    #[cfg(not(windows))]
    {
        anyhow::bail!("系统服务管理当前仅支持 Windows")
    }
}

pub fn set_service_autostart(enabled: bool) -> Result<()> {
    #[cfg(windows)]
    {
        if enabled {
            run_service_cli_elevated("autostart on")
        } else {
            run_service_cli_elevated("autostart off")
        }
    }
    #[cfg(not(windows))]
    {
        let _ = enabled;
        anyhow::bail!("系统服务管理当前仅支持 Windows")
    }
}

#[cfg(windows)]
fn run_service_cli_elevated(args: &str) -> Result<()> {
    use anyhow::Context;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;

    let current_exe = std::env::current_exe().context("failed to resolve current exe path")?;
    let service_exe = current_exe
        .parent()
        .context("failed to resolve exe directory")?
        .join("veloproxy-service.exe");

    if !service_exe.exists() {
        anyhow::bail!(
            "未找到服务程序: {}，请确保 veloproxy-service.exe 与 veloproxy.exe 在同一目录",
            service_exe.display()
        );
    }

    fn to_wide(s: &OsStr) -> Vec<u16> {
        s.encode_wide().chain(std::iter::once(0)).collect()
    }

    let verb = to_wide(OsStr::new("runas"));
    let file = to_wide(service_exe.as_os_str());
    let params = to_wide(OsStr::new(args));

    let ret = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            file.as_ptr(),
            params.as_ptr(),
            std::ptr::null(),
            SW_HIDE,
        )
    };

    if (ret as isize) <= 32 {
        anyhow::bail!("请求管理员权限执行服务操作失败（可能被用户取消 UAC）");
    }

    Ok(())
}
