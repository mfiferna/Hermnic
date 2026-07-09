//! Finds installed Chromium-family browsers.
//!
//! Windows: the StartMenuInternet registry keys (port of BrowserCatalog.cs — the parsing is
//! platform-independent and testable everywhere via the `RegistryReader` trait).
//! Linux: well-known executable names on PATH and in common install locations.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserInfo {
    pub name: String,
    pub exe_path: String,
}

/// Registry access behind a trait so browser detection is testable. Key paths are full,
/// e.g. `HKEY_LOCAL_MACHINE\SOFTWARE\Clients\StartMenuInternet`.
pub trait RegistryReader {
    fn sub_key_names(&self, key_path: &str) -> Vec<String>;
    fn default_value(&self, key_path: &str) -> Option<String>;
}

const BASE_PATHS: [&str; 3] = [
    r"HKEY_LOCAL_MACHINE\SOFTWARE\Clients\StartMenuInternet",
    r"HKEY_LOCAL_MACHINE\SOFTWARE\WOW6432Node\Clients\StartMenuInternet",
    r"HKEY_CURRENT_USER\SOFTWARE\Clients\StartMenuInternet",
];

const CHROMIUM_EXE_NAMES: [&str; 6] = [
    "chrome.exe",
    "msedge.exe",
    "brave.exe",
    "vivaldi.exe",
    "opera.exe",
    "chromium.exe",
];

/// Finds Chromium-family browsers via the StartMenuInternet registry keys, deduped by exe
/// path, sorted by name (case-insensitive).
pub fn chromium_browsers_from_registry(registry: &dyn RegistryReader) -> Vec<BrowserInfo> {
    let mut by_path: Vec<BrowserInfo> = Vec::new();
    for base_path in BASE_PATHS {
        for sub_key in registry.sub_key_names(base_path) {
            let command = registry.default_value(&format!(r"{base_path}\{sub_key}\shell\open\command"));
            let Some(exe_path) = extract_exe_path(command.as_deref()) else {
                continue;
            };
            let file_name = exe_path
                .rsplit(['\\', '/'])
                .next()
                .unwrap_or(&exe_path)
                .to_ascii_lowercase();
            if !CHROMIUM_EXE_NAMES.contains(&file_name.as_str()) {
                continue;
            }
            if by_path.iter().any(|b| b.exe_path.eq_ignore_ascii_case(&exe_path)) {
                continue;
            }
            let name = registry
                .default_value(&format!(r"{base_path}\{sub_key}"))
                .unwrap_or_else(|| sub_key.clone());
            by_path.push(BrowserInfo { name, exe_path });
        }
    }
    by_path.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    by_path
}

pub(crate) fn extract_exe_path(command: Option<&str>) -> Option<String> {
    let command = command?.trim();
    if command.is_empty() {
        return None;
    }
    if let Some(stripped) = command.strip_prefix('"') {
        let close = stripped.find('"')?;
        if close == 0 {
            return None;
        }
        return Some(stripped[..close].to_string());
    }
    Some(command.to_string())
}

/// Detects installed Chromium-family browsers for the current platform.
pub fn detect_browsers() -> Vec<BrowserInfo> {
    #[cfg(windows)]
    {
        chromium_browsers_from_registry(&windows::WindowsRegistryReader)
    }
    #[cfg(target_os = "linux")]
    {
        linux::detect()
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        Vec::new()
    }
}

#[cfg(windows)]
mod windows {
    use super::RegistryReader;
    use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
    use winreg::RegKey;

    pub struct WindowsRegistryReader;

    fn open(key_path: &str) -> Option<RegKey> {
        let (hive_name, sub_path) = key_path.split_once('\\')?;
        let hive = match hive_name {
            "HKEY_LOCAL_MACHINE" => RegKey::predef(HKEY_LOCAL_MACHINE),
            "HKEY_CURRENT_USER" => RegKey::predef(HKEY_CURRENT_USER),
            _ => return None,
        };
        hive.open_subkey(sub_path).ok()
    }

    impl RegistryReader for WindowsRegistryReader {
        fn sub_key_names(&self, key_path: &str) -> Vec<String> {
            match open(key_path) {
                Some(key) => key.enum_keys().filter_map(Result::ok).collect(),
                None => Vec::new(),
            }
        }

        fn default_value(&self, key_path: &str) -> Option<String> {
            open(key_path)?.get_value::<String, _>("").ok()
        }
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::BrowserInfo;
    use std::path::{Path, PathBuf};

    /// (display name, executable candidates in preference order)
    const KNOWN: [(&str, &[&str]); 6] = [
        ("Google Chrome", &["google-chrome-stable", "google-chrome"]),
        ("Chromium", &["chromium", "chromium-browser"]),
        ("Brave", &["brave-browser", "brave"]),
        ("Microsoft Edge", &["microsoft-edge-stable", "microsoft-edge"]),
        ("Vivaldi", &["vivaldi-stable", "vivaldi"]),
        ("Opera", &["opera"]),
    ];

    pub fn detect() -> Vec<BrowserInfo> {
        let mut found = Vec::new();
        for (name, candidates) in KNOWN {
            if let Some(path) = candidates.iter().find_map(|c| which(c)) {
                found.push(BrowserInfo {
                    name: name.to_string(),
                    exe_path: path.to_string_lossy().into_owned(),
                });
            }
        }
        found.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        found
    }

    fn which(exe: &str) -> Option<PathBuf> {
        let path_var = std::env::var_os("PATH")?;
        for dir in std::env::split_paths(&path_var).chain([PathBuf::from("/usr/bin"), PathBuf::from("/usr/local/bin"), PathBuf::from("/opt/brave.com/brave"), PathBuf::from("/opt/google/chrome")]) {
            let candidate = dir.join(exe);
            if is_executable(&candidate) {
                return Some(candidate);
            }
        }
        None
    }

    fn is_executable(path: &Path) -> bool {
        use std::os::unix::fs::PermissionsExt;
        path.metadata()
            .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// Port of FakeRegistry from BrowserCatalogTests.cs.
    #[derive(Default)]
    struct FakeRegistry {
        sub_keys: HashMap<String, Vec<String>>,
        values: HashMap<String, String>,
    }

    impl FakeRegistry {
        fn add_browser(&mut self, hive_base: &str, sub_key: &str, display_name: Option<&str>, command: Option<&str>) {
            self.sub_keys
                .entry(hive_base.to_string())
                .or_default()
                .push(sub_key.to_string());
            if let Some(name) = display_name {
                self.values.insert(format!(r"{hive_base}\{sub_key}"), name.to_string());
            }
            if let Some(cmd) = command {
                self.values
                    .insert(format!(r"{hive_base}\{sub_key}\shell\open\command"), cmd.to_string());
            }
        }
    }

    impl RegistryReader for FakeRegistry {
        fn sub_key_names(&self, key_path: &str) -> Vec<String> {
            self.sub_keys.get(key_path).cloned().unwrap_or_default()
        }

        fn default_value(&self, key_path: &str) -> Option<String> {
            self.values.get(key_path).cloned()
        }
    }

    const HKLM: &str = r"HKEY_LOCAL_MACHINE\SOFTWARE\Clients\StartMenuInternet";
    const HKCU: &str = r"HKEY_CURRENT_USER\SOFTWARE\Clients\StartMenuInternet";

    #[test]
    fn finds_chrome_with_quoted_command() {
        let mut registry = FakeRegistry::default();
        registry.add_browser(
            HKLM,
            "Google Chrome",
            Some("Google Chrome"),
            Some(r#""C:\Program Files\Google\Chrome\Application\chrome.exe" -- "%1""#),
        );
        let browsers = chromium_browsers_from_registry(&registry);
        assert_eq!(1, browsers.len());
        assert_eq!("Google Chrome", browsers[0].name);
        assert_eq!(r"C:\Program Files\Google\Chrome\Application\chrome.exe", browsers[0].exe_path);
    }

    #[test]
    fn finds_browser_with_unquoted_command() {
        let mut registry = FakeRegistry::default();
        registry.add_browser(HKLM, "Brave", Some("Brave"), Some(r"C:\Brave\brave.exe"));
        let browsers = chromium_browsers_from_registry(&registry);
        assert_eq!(1, browsers.len());
        assert_eq!(r"C:\Brave\brave.exe", browsers[0].exe_path);
    }

    #[test]
    fn skips_non_chromium_browsers() {
        let mut registry = FakeRegistry::default();
        registry.add_browser(HKLM, "Firefox", Some("Mozilla Firefox"), Some(r#""C:\FF\firefox.exe""#));
        assert!(chromium_browsers_from_registry(&registry).is_empty());
    }

    #[test]
    fn dedupes_same_exe_across_hives() {
        let mut registry = FakeRegistry::default();
        registry.add_browser(HKLM, "Google Chrome", Some("Google Chrome"), Some(r#""C:\Chrome\chrome.exe""#));
        registry.add_browser(HKCU, "Google Chrome", Some("Google Chrome"), Some(r#""C:\Chrome\chrome.exe""#));
        assert_eq!(1, chromium_browsers_from_registry(&registry).len());
    }

    #[test]
    fn falls_back_to_subkey_name_when_display_name_missing() {
        let mut registry = FakeRegistry::default();
        registry.add_browser(HKLM, "VivaldiKey", None, Some(r"C:\Vivaldi\vivaldi.exe"));
        let browsers = chromium_browsers_from_registry(&registry);
        assert_eq!("VivaldiKey", browsers[0].name);
    }

    #[test]
    fn handles_missing_command_and_empty_registry() {
        let mut registry = FakeRegistry::default();
        registry.add_browser(HKLM, "Broken", Some("Broken"), None);
        assert!(chromium_browsers_from_registry(&registry).is_empty());
        assert!(chromium_browsers_from_registry(&FakeRegistry::default()).is_empty());
    }

    #[test]
    fn extract_exe_path_handles_edge_cases() {
        assert_eq!(None, extract_exe_path(None));
        assert_eq!(None, extract_exe_path(Some("   ")));
        assert_eq!(None, extract_exe_path(Some(r#""unterminated"#)));
        assert_eq!(Some("plain.exe".to_string()), extract_exe_path(Some("plain.exe")));
    }
}
