use anyhow::{Context, Result};
use std::ffi::OsString;
use std::time::Duration;
use tokio_util::sync::CancellationToken;
use tracing::{error, info};
use veloproxy_core::{AppConfig, ServiceRunner};
use windows_service::service::{
    ServiceAccess, ServiceAction, ServiceActionType, ServiceControl, ServiceControlAccept,
    ServiceErrorControl, ServiceExitCode, ServiceFailureActions, ServiceFailureResetPeriod,
    ServiceInfo, ServiceStartType, ServiceState, ServiceStatus, ServiceType,
};
use windows_service::service_control_handler::{self, ServiceControlHandlerResult};
use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};
use windows_service::{define_windows_service, service_dispatcher};

pub const SERVICE_NAME: &str = "VeloProxyService";
pub const SERVICE_DISPLAY_NAME: &str = "VeloProxy Proxy Service";
pub const SERVICE_DESCRIPTION: &str =
    "Lightweight SOCKS5 (TCP/UDP), HTTP proxy & TCP/UDP port forwarder (VeloProxy)";

define_windows_service!(ffi_service_main, service_main);

pub fn run_as_windows_service() -> Result<()> {
    service_dispatcher::start(SERVICE_NAME, ffi_service_main)
        .context("failed to start Windows service dispatcher")
}

fn service_main(_arguments: Vec<OsString>) {
    if let Err(e) = run_service_inner() {
        error!("VeloProxyService error: {e:#}");
    }
}

fn run_service_inner() -> Result<()> {
    let shutdown = CancellationToken::new();
    let shutdown_handler = shutdown.clone();

    let status_handle = service_control_handler::register(
        SERVICE_NAME,
        move |control_event| match control_event {
            ServiceControl::Stop | ServiceControl::Shutdown => {
                info!("SCM requested service stop/shutdown");
                shutdown_handler.cancel();
                ServiceControlHandlerResult::NoError
            }
            ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
            _ => ServiceControlHandlerResult::NotImplemented,
        },
    )?;

    status_handle.set_service_status(ServiceStatus {
        service_type: ServiceType::OWN_PROCESS,
        current_state: ServiceState::Running,
        controls_accepted: ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN,
        exit_code: ServiceExitCode::Win32(0),
        checkpoint: 0,
        wait_hint: Duration::default(),
        process_id: None,
    })?;

    let config_path = AppConfig::default_config_path();
    let status_path = AppConfig::default_status_path();

    let rt = tokio::runtime::Runtime::new()?;
    let run_result = rt.block_on(async {
        let runner = ServiceRunner::new(config_path, status_path);
        runner.run(shutdown).await
    });

    let exit_code = if run_result.is_ok() { 0 } else { 1 };
    let _ = status_handle.set_service_status(ServiceStatus {
        service_type: ServiceType::OWN_PROCESS,
        current_state: ServiceState::Stopped,
        controls_accepted: ServiceControlAccept::empty(),
        exit_code: ServiceExitCode::Win32(exit_code),
        checkpoint: 0,
        wait_hint: Duration::default(),
        process_id: None,
    });

    run_result
}

pub fn install_service(auto_start: bool) -> Result<()> {
    let manager =
        ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CREATE_SERVICE)
            .context("failed to open Windows Service Control Manager (Administrator privileges required)")?;

    let exe_path = std::env::current_exe().context("failed to resolve current executable path")?;
    let start_type = if auto_start {
        ServiceStartType::AutoStart
    } else {
        ServiceStartType::OnDemand
    };

    let service_info = ServiceInfo {
        name: OsString::from(SERVICE_NAME),
        display_name: OsString::from(SERVICE_DISPLAY_NAME),
        service_type: ServiceType::OWN_PROCESS,
        start_type,
        error_control: ServiceErrorControl::Normal,
        executable_path: exe_path,
        launch_arguments: vec![OsString::from("service")],
        dependencies: vec![],
        account_name: None, // LocalSystem
        account_password: None,
    };

    let service = manager
        .create_service(&service_info, ServiceAccess::CHANGE_CONFIG | ServiceAccess::START)
        .context("failed to create VeloProxyService")?;

    let _ = service.set_description(SERVICE_DESCRIPTION);

    // Configure automatic recovery (restart after 3s on unexpected failure, equivalent to --forever)
    let recovery = ServiceFailureActions {
        reset_period: ServiceFailureResetPeriod::After(Duration::from_secs(86400)),
        reboot_msg: None,
        command: None,
        actions: Some(vec![
            ServiceAction {
                action_type: ServiceActionType::Restart,
                delay: Duration::from_secs(3),
            },
            ServiceAction {
                action_type: ServiceActionType::Restart,
                delay: Duration::from_secs(3),
            },
            ServiceAction {
                action_type: ServiceActionType::Restart,
                delay: Duration::from_secs(5),
            },
        ]),
    };
    let _ = service.update_failure_actions(recovery);
    let _ = service.set_failure_actions_on_non_crash_failures(true);

    // Ensure default config exists so the service starts cleanly
    let _ = AppConfig::load_or_default(&AppConfig::default_config_path());

    info!("Installed {SERVICE_NAME} successfully (auto_start={auto_start})");
    Ok(())
}

pub fn uninstall_service() -> Result<()> {
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
        .context("failed to open Windows Service Control Manager")?;
    let service = manager
        .open_service(
            SERVICE_NAME,
            ServiceAccess::STOP | ServiceAccess::DELETE | ServiceAccess::QUERY_STATUS,
        )
        .context("failed to open VeloProxyService")?;

    let _ = service.stop();
    std::thread::sleep(Duration::from_millis(500));
    service.delete().context("failed to delete VeloProxyService")?;
    info!("Uninstalled {SERVICE_NAME}");
    Ok(())
}

pub fn start_service() -> Result<()> {
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)?;
    let service = manager.open_service(SERVICE_NAME, ServiceAccess::START)?;
    service
        .start(&[] as &[&str])
        .context("failed to start VeloProxyService")?;
    info!("Started {SERVICE_NAME}");
    Ok(())
}

pub fn stop_service() -> Result<()> {
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)?;
    let service = manager.open_service(SERVICE_NAME, ServiceAccess::STOP)?;
    service.stop().context("failed to stop VeloProxyService")?;
    info!("Stopped {SERVICE_NAME}");
    Ok(())
}

pub fn set_service_autostart(enabled: bool) -> Result<()> {
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)?;
    let service = manager.open_service(
        SERVICE_NAME,
        ServiceAccess::QUERY_CONFIG | ServiceAccess::CHANGE_CONFIG,
    )?;
    let cfg = service.query_config()?;
    let start_type = if enabled {
        ServiceStartType::AutoStart
    } else {
        ServiceStartType::OnDemand
    };
    let info = ServiceInfo {
        name: OsString::from(SERVICE_NAME),
        display_name: cfg.display_name,
        service_type: cfg.service_type,
        start_type,
        error_control: cfg.error_control,
        executable_path: cfg.executable_path,
        launch_arguments: vec![OsString::from("service")],
        dependencies: cfg.dependencies,
        account_name: cfg.account_name,
        account_password: None,
    };
    service.change_config(&info)?;
    info!("Updated {SERVICE_NAME} auto_start={enabled}");
    Ok(())
}

pub fn query_service_status() -> Result<String> {
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)?;
    let service = manager.open_service(SERVICE_NAME, ServiceAccess::QUERY_STATUS)?;
    let status = service.query_status()?;
    Ok(format!("{:?}", status.current_state))
}
