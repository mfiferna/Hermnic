//! Launches a Chromium-family browser through a session's proxy. Port of BrowserLauncher.cs.

use std::path::PathBuf;
use std::process::Command;

use crate::browsers::BrowserInfo;
use crate::i18n::{tr1, TextKey};

/// `UserDefault` omits `--user-data-dir`; note that Chromium silently ignores
/// `--proxy-server` when an instance with that profile is already running, so
/// `UserDefault` only works when the browser is fully closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProfileMode {
    #[default]
    Isolated,
    UserDefault,
}

/// Starts the browser through the session's proxy. Returns the process id.
pub fn launch(
    browser: &BrowserInfo,
    proxy_port: u16,
    nic_id: &str,
    profile_mode: ProfileMode,
) -> Result<u32, String> {
    ensure_launch_allowed(browser, profile_mode)?;
    let profile_dir = match profile_mode {
        ProfileMode::Isolated => Some(profile_dir(&browser.name, nic_id)),
        ProfileMode::UserDefault => None,
    };
    let args = build_arguments(proxy_port, profile_dir.as_deref());
    let child = Command::new(&browser.exe_path)
        .args(&args)
        .spawn()
        .map_err(|_| tr1(TextKey::FailedToStartBrowser, &browser.name))?;
    Ok(child.id())
}

pub fn ensure_launch_allowed(browser: &BrowserInfo, profile_mode: ProfileMode) -> Result<(), String> {
    if profile_mode != ProfileMode::UserDefault {
        return Ok(());
    }
    if is_browser_running(browser) {
        return Err(tr1(TextKey::BrowserAlreadyRunning, &browser.name));
    }
    Ok(())
}

/// True if a process with this browser's executable is already running.
pub fn is_browser_running(browser: &BrowserInfo) -> bool {
    #[cfg(target_os = "linux")]
    {
        let target = std::fs::canonicalize(&browser.exe_path).unwrap_or_else(|_| PathBuf::from(&browser.exe_path));
        let Ok(entries) = std::fs::read_dir("/proc") else {
            return false;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            if !name.to_string_lossy().chars().all(|c| c.is_ascii_digit()) {
                continue;
            }
            if let Ok(exe) = std::fs::read_link(entry.path().join("exe")) {
                if exe == target {
                    return true;
                }
            }
        }
        false
    }
    #[cfg(windows)]
    {
        // Image-name match via tasklist; like the C# fallback, ambiguity errs toward "running".
        let image = std::path::Path::new(&browser.exe_path)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let output = Command::new("tasklist")
            .args(["/FO", "CSV", "/NH", "/FI", &format!("IMAGENAME eq {image}")])
            .output();
        match output {
            Ok(output) => {
                let text = String::from_utf8_lossy(&output.stdout).to_ascii_lowercase();
                text.contains(&image.to_ascii_lowercase())
            }
            Err(_) => true,
        }
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        false
    }
}

pub fn build_arguments(proxy_port: u16, profile_dir: Option<&str>) -> Vec<String> {
    let mut args = vec![
        format!("--proxy-server=http://127.0.0.1:{proxy_port}"),
        "--proxy-bypass-list=<-loopback>".to_string(),
    ];
    if let Some(dir) = profile_dir {
        args.push(format!("--user-data-dir={dir}"));
    }
    args.push("--no-first-run".to_string());
    args.push("--no-default-browser-check".to_string());
    args
}

/// Per-browser, per-NIC persistent profile directory
/// (%LOCALAPPDATA%\\HermNIC\\Profiles on Windows, ~/.local/share/HermNIC/Profiles on Linux).
pub fn profile_dir(browser_name: &str, nic_id: &str) -> String {
    let base = dirs::data_local_dir().unwrap_or_else(|| PathBuf::from("."));
    base.join("HermNIC")
        .join("Profiles")
        .join(sanitize(&format!("{browser_name}-{nic_id}")))
        .to_string_lossy()
        .into_owned()
}

fn sanitize(value: &str) -> String {
    value
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    // Port of BrowserLauncherTests.cs

    #[test]
    fn builds_proxy_and_isolation_arguments() {
        let args = build_arguments(4242, Some("/tmp/profile dir"));
        assert!(args.contains(&"--proxy-server=http://127.0.0.1:4242".to_string()));
        assert!(args.contains(&"--proxy-bypass-list=<-loopback>".to_string()));
        assert!(args.contains(&"--user-data-dir=/tmp/profile dir".to_string()));
        assert!(args.contains(&"--no-first-run".to_string()));
        assert!(args.contains(&"--no-default-browser-check".to_string()));
    }

    #[test]
    fn omits_user_data_dir_when_no_profile() {
        let args = build_arguments(4242, None);
        assert!(!args.iter().any(|a| a.starts_with("--user-data-dir")));
    }

    #[test]
    fn profile_dir_is_sanitized_and_stable() {
        let a = profile_dir("Google Chrome", "{ABC-123}");
        let b = profile_dir("Google Chrome", "{ABC-123}");
        assert_eq!(a, b);
        let leaf = a.rsplit(['/', '\\']).next().unwrap();
        assert_eq!("Google_Chrome-_ABC-123_", leaf);
    }
}
