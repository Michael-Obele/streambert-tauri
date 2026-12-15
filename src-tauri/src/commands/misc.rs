#[tauri::command]
pub fn get_app_version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

#[tauri::command]
pub fn get_platform() -> String {
    match std::env::consts::OS {
        "linux" => "linux".to_string(),
        "windows" => "win32".to_string(),
        "macos" => "darwin".to_string(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn platform_is_known() {
        let platform = get_platform();
        assert!(!platform.is_empty(), "platform must not be empty");
        assert!(
            matches!(platform.as_str(), "linux" | "win32" | "darwin"),
            "unexpected platform: {platform}"
        );
    }
}
