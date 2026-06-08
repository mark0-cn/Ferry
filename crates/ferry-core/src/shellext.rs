//! Windows Explorer right-click "Send with Ferry" integration.
//!
//! Registers an HKCU shell verb for all files that runs `ferry-gui --send "%1"`.
//! No-ops on non-Windows targets.

#[cfg(windows)]
pub fn register_send_menu() -> std::io::Result<()> {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;

    let exe = std::env::current_exe()?;
    let exe = exe.to_string_lossy().to_string();
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);

    let (verb, _) = hkcu.create_subkey(r"Software\Classes\*\shell\FerrySend")?;
    verb.set_value("", &"用 Ferry 发送")?;
    verb.set_value("Icon", &format!("\"{exe}\",0"))?;

    let (cmd, _) = hkcu.create_subkey(r"Software\Classes\*\shell\FerrySend\command")?;
    cmd.set_value("", &format!("\"{exe}\" --send \"%1\""))?;
    Ok(())
}

#[cfg(windows)]
pub fn unregister_send_menu() -> std::io::Result<()> {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;

    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let _ = hkcu.delete_subkey_all(r"Software\Classes\*\shell\FerrySend");
    Ok(())
}

#[cfg(windows)]
pub fn is_registered() -> bool {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;

    RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(r"Software\Classes\*\shell\FerrySend")
        .is_ok()
}

#[cfg(not(windows))]
pub fn register_send_menu() -> std::io::Result<()> {
    Ok(())
}

#[cfg(not(windows))]
pub fn unregister_send_menu() -> std::io::Result<()> {
    Ok(())
}

#[cfg(not(windows))]
pub fn is_registered() -> bool {
    false
}
