//! Localization: English and Czech, selected once at startup (`--lang en|cs`, defaulting
//! to the system locale). Port of Localizer.cs, trimmed to the keys the core and TUI use.

use std::sync::atomic::{AtomicU8, Ordering};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    En,
    Cs,
}

static CURRENT: AtomicU8 = AtomicU8::new(u8::MAX); // MAX = uninitialized, resolve from env

pub fn current_lang() -> Lang {
    match CURRENT.load(Ordering::Relaxed) {
        0 => Lang::En,
        1 => Lang::Cs,
        _ => {
            let detected = detect_system_lang();
            set_lang(detected);
            detected
        }
    }
}

pub fn set_lang(lang: Lang) {
    CURRENT.store(if lang == Lang::Cs { 1 } else { 0 }, Ordering::Relaxed);
}

/// Accepts "en", "en-US", "cs", "cs-CZ" (any case). Returns false otherwise.
pub fn try_set_lang(code: &str) -> bool {
    match code.trim().to_ascii_lowercase().as_str() {
        "cs" | "cs-cz" => {
            set_lang(Lang::Cs);
            true
        }
        "en" | "en-us" => {
            set_lang(Lang::En);
            true
        }
        _ => false,
    }
}

fn detect_system_lang() -> Lang {
    let locale = std::env::var("LC_ALL")
        .or_else(|_| std::env::var("LC_MESSAGES"))
        .or_else(|_| std::env::var("LANG"))
        .unwrap_or_default()
        .to_ascii_lowercase();
    if locale.starts_with("cs") {
        Lang::Cs
    } else {
        Lang::En
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextKey {
    AppTitle,
    Quit,
    Refresh,
    NoUsableNicsDetected,
    NoChromiumDetectedManualAvailable,
    MainInstruction,
    NicRowInstruction,
    Manual,
    Dns,
    Stop,
    DefaultProfileButton,
    DnsDialogTitle,
    DnsDialogPrompt,
    Cancel,
    Apply,
    InvalidDnsMessage,
    LaunchFailedTitle,
    StartProxyFailedTitle,
    StopProxyFailedTitle,
    DnsLabel,
    Ipv4Label,
    Ipv6Label,
    DnsOverrideSuffix,
    None,
    Stopped,
    PendingDns,
    ProxyStatus,
    BrowsersCount,
    ConnectionsCount,
    ErrorStatus,
    BrowserAlreadyRunning,
    FailedToStartBrowser,
    NicKindEthernet,
    NicKindWireless,
    NicKindOtherConnection,
    ThroughputRateLine,
    ThroughputTotalLine,
    LogTab,
    LogEmptyState,
    ClearLog,
    ConnectionsTab,
    NoBrowsersDetected,
}

/// Returns the template for `key` in the current language. Placeholders are `{0}`, `{1}`.
pub fn tr(key: TextKey) -> &'static str {
    match current_lang() {
        Lang::En => english(key),
        Lang::Cs => czech(key),
    }
}

/// `tr` with `{0}` substituted.
pub fn tr1(key: TextKey, a: &str) -> String {
    tr(key).replace("{0}", a)
}

/// `tr` with `{0}` and `{1}` substituted.
pub fn tr2(key: TextKey, a: &str, b: &str) -> String {
    tr(key).replace("{0}", a).replace("{1}", b)
}

fn english(key: TextKey) -> &'static str {
    use TextKey::*;
    match key {
        AppTitle => "HermNIC",
        Quit => "Quit",
        Refresh => "Refresh",
        NoUsableNicsDetected => "No usable internet connection was found.",
        NoChromiumDetectedManualAvailable => "No browser was found, but you can still start the proxy manually.",
        MainInstruction => "Pick a connection, then open a browser on it.",
        NicRowInstruction => "Close all windows of that browser first, or it won't pick up the proxy.",
        Manual => "Manual",
        Dns => "DNS",
        Stop => "Stop",
        DefaultProfileButton => "{0} Default",
        DnsDialogTitle => "Custom DNS – {0}",
        DnsDialogPrompt => "Leave blank to use this connection's default DNS server.",
        Cancel => "Cancel",
        Apply => "Apply",
        InvalidDnsMessage => "\u{201c}{0}\u{201d} isn't a valid IP address.",
        LaunchFailedTitle => "Couldn't start the browser",
        StartProxyFailedTitle => "Couldn't start the proxy",
        StopProxyFailedTitle => "Couldn't stop the proxy",
        DnsLabel => "DNS: {0}",
        Ipv4Label => "IPv4: {0}",
        Ipv6Label => "IPv6: {0}",
        DnsOverrideSuffix => "{0} (custom)",
        None => "none",
        Stopped => "stopped",
        PendingDns => "stopped · custom DNS {0} pending",
        ProxyStatus => "proxy {0}",
        BrowsersCount => "{0} browsers",
        ConnectionsCount => "{0} conns",
        ErrorStatus => "error: {0}",
        BrowserAlreadyRunning => "{0} is already running. Close all its windows first, or it won't pick up the proxy settings.",
        FailedToStartBrowser => "Couldn't start {0}",
        NicKindEthernet => "Wired connection",
        NicKindWireless => "Wi-Fi",
        NicKindOtherConnection => "Other connection",
        ThroughputRateLine => "↓ {0} · ↑ {1}",
        ThroughputTotalLine => "↓ {0} · ↑ {1} total",
        LogTab => "Log",
        LogEmptyState => "No connection errors yet.",
        ClearLog => "Clear",
        ConnectionsTab => "Connections",
        NoBrowsersDetected => "No browser was found. You can still start the proxy manually and point another app at it.",
    }
}

fn czech(key: TextKey) -> &'static str {
    use TextKey::*;
    match key {
        AppTitle => "HermNIC",
        Quit => "Konec",
        Refresh => "Obnovit",
        NoUsableNicsDetected => "Nenašli jsme žádné použitelné připojení k internetu.",
        NoChromiumDetectedManualAvailable => "Nenašli jsme žádný prohlížeč, ale proxy si můžete spustit ručně.",
        MainInstruction => "Vyberte připojení a otevřete na něm prohlížeč.",
        NicRowInstruction => "Ve výchozím prohlížeči nejdřív zavřete všechna jeho okna.",
        Manual => "Ručně",
        Dns => "DNS",
        Stop => "Zastavit",
        DefaultProfileButton => "{0} výchozí profil",
        DnsDialogTitle => "Vlastní DNS – {0}",
        DnsDialogPrompt => "Nechte prázdné pro výchozí DNS server tohoto připojení.",
        Cancel => "Zrušit",
        Apply => "Použít",
        InvalidDnsMessage => "„{0}“ není platná IP adresa.",
        LaunchFailedTitle => "Prohlížeč se nepodařilo spustit",
        StartProxyFailedTitle => "Proxy se nepodařilo spustit",
        StopProxyFailedTitle => "Proxy se nepodařilo zastavit",
        DnsLabel => "DNS: {0}",
        Ipv4Label => "IPv4: {0}",
        Ipv6Label => "IPv6: {0}",
        DnsOverrideSuffix => "{0} (vlastní)",
        None => "žádné",
        Stopped => "zastaveno",
        PendingDns => "zastaveno · čeká vlastní DNS {0}",
        ProxyStatus => "proxy {0}",
        BrowsersCount => "{0} prohlížečů",
        ConnectionsCount => "{0} spojení",
        ErrorStatus => "chyba: {0}",
        BrowserAlreadyRunning => "{0} už běží. Nejdřív zavřete všechna jeho okna – jinak si nemusí nastavení proxy všimnout.",
        FailedToStartBrowser => "{0} se nepodařilo spustit",
        NicKindEthernet => "Kabelové připojení",
        NicKindWireless => "Wi-Fi",
        NicKindOtherConnection => "Jiné připojení",
        ThroughputRateLine => "↓ {0} · ↑ {1}",
        ThroughputTotalLine => "↓ {0} · ↑ {1} celkem",
        LogTab => "Log",
        LogEmptyState => "Zatím žádné chyby připojení.",
        ClearLog => "Vymazat",
        ConnectionsTab => "Připojení",
        NoBrowsersDetected => "Nenašli jsme žádný prohlížeč. Proxy si můžete spustit ručně a použít ji v jiné aplikaci.",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn try_set_lang_accepts_known_codes() {
        assert!(try_set_lang("en"));
        assert_eq!(Lang::En, current_lang());
        assert!(try_set_lang("CS-cz"));
        assert_eq!(Lang::Cs, current_lang());
        assert!(!try_set_lang("de"));
        assert!(!try_set_lang(""));
        set_lang(Lang::En);
    }

    #[test]
    fn formats_placeholders() {
        set_lang(Lang::En);
        assert_eq!("proxy http://127.0.0.1:1", tr1(TextKey::ProxyStatus, "http://127.0.0.1:1"));
        assert_eq!("↓ a · ↑ b", tr2(TextKey::ThroughputRateLine, "a", "b"));
    }
}
