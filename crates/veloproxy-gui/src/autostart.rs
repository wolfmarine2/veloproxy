use anyhow::Result;

#[cfg(windows)]
const RUN_KEY_PATH: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
#[cfg(windows)]
const VALUE_NAME: &str = "VeloProxy";

/// Check if the VeloProxy GUI client is configured to auto-start on user login.
pub fn is_gui_autostart_enabled() -> bool {
    #[cfg(windows)]
    {
        use winreg::enums::HKEY_CURRENT_USER;
        use winreg::RegKey;

        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        if let Ok(key) = hkcu.open_subkey(RUN_KEY_PATH) {
            let val: std::io::Result<String> = key.get_value(VALUE_NAME);
            return val.is_ok();
        }
        false
    }

    #[cfg(not(windows))]
    {
        false
    }
}

/// Enable or disable GUI client auto-start on user login (starts minimized to tray).
pub fn set_gui_autostart(enabled: bool) -> Result<()> {
    #[cfg(windows)]
    {
        use anyhow::Context;
        use winreg::enums::{HKEY_CURRENT_USER, KEY_WRITE};
        use winreg::RegKey;

        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let key = hkcu
            .open_subkey_with_flags(RUN_KEY_PATH, KEY_WRITE)
            .context("failed to open HKCU Run registry key")?;

        if enabled {
            let exe = std::env::current_exe().context("failed to resolve current exe path")?;
            let cmd = format!("\"{}\" --minimized", exe.display());
            key.set_value(VALUE_NAME, &cmd)
                .context("failed to write auto-start registry value")?;
        } else {
            let _ = key.delete_value(VALUE_NAME);
        }
        Ok(())
    }

    #[cfg(not(windows))]
    {
        let _ = enabled;
        anyhow::bail!("开机自启配置当前仅支持 Windows，Linux/macOS 将在后续版本支持")
    }
}
