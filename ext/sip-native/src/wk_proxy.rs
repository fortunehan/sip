/**
 * [INPUT]: subcast_core::net::on_proxy_change, reqwest::Url, urlencoding, src/macos_wk_proxy.m C ABI on macOS
 * [OUTPUT]: exports install, check_new_setting, parse, WebProxy, ProxyIssue
 * [POS]: macOS WKWebViews follow the proxy set in Sip from startup and after each change. Settings are checked before saving. Other platforms are untouched.
 * [PROTOCOL]: Update this header on change, then check AGENTS.md
 */
use reqwest::Url;

/// How WebKit routes web pages for the proxy set in Sip.
#[derive(Debug, PartialEq, Eq)]
pub enum WebProxy {
    /// Nothing set: WebKit follows the system settings.
    System,
    Http {
        tls: bool,
        host: String,
        port: u16,
        auth: Option<(String, String)>,
    },
    Socks5 {
        host: String,
        port: u16,
        auth: Option<(String, String)>,
    },
    /// Set, but WebKit cannot use it: web pages get no route instead of going direct.
    Blocked,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ProxyIssue {
    /// Malformed: Settings keep the old value.
    Invalid(&'static str),
    /// Usable by Sip's other requests but not by WebKit.
    Unsupported(&'static str),
}

impl ProxyIssue {
    pub fn message(&self) -> &'static str {
        match self {
            ProxyIssue::Invalid(m) | ProxyIssue::Unsupported(m) => m,
        }
    }
}

const FORMAT: &str =
    "代理地址格式无效，请填写如 http://127.0.0.1:7890 或 socks5://127.0.0.1:7891 的地址。";
const PORT: &str = "代理端口无效，请填写 1 到 65535 之间的端口。";
const PATH: &str = "代理地址只填协议、主机和端口，不能带路径或参数。";
const PASSWORD_ONLY: &str = "代理地址里有密码但没有用户名，请补上用户名或去掉密码。";
const SCHEME: &str = "不支持这种代理协议，请使用 http、https、socks5 或 socks5h。";
pub const SOCKS4: &str = "代理已保存，音视频等其他请求照常使用它。网页、登录窗口和网页导出不支持 SOCKS4/SOCKS4a，它们的新连接不再联网（本机内容除外）；已建立的连接可能沿用原路线，完全退出 Sip 后重新打开即可全部停止。需要网页联网请改用 HTTP、HTTPS 或 SOCKS5 代理。";
pub const OLD_MACOS: &str = "代理已保存。网页、登录窗口和网页导出需要 macOS 14 或更高版本才能使用它，在此之前仍跟随系统代理。";
pub const SWITCHED: &str = "代理已保存。网页、登录窗口和网页导出的新连接立即使用它；已建立的连接可能沿用原路线，完全退出 Sip 后重新打开即可全部切换。";
pub const CLEARED: &str = "代理已清空。网页、登录窗口和网页导出的新连接改为跟随系统代理；已建立的连接可能沿用原路线，完全退出 Sip 后重新打开即可全部切换。";

/// Reads the proxy setting the way WebKit will use it. Credentials are only ever returned, never logged.
pub fn parse(raw: &str) -> Result<WebProxy, ProxyIssue> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(WebProxy::System);
    }
    if trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(ProxyIssue::Invalid(FORMAT));
    }
    let full = if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("http://{trimmed}")
    };
    let url = Url::parse(&full).map_err(|e| {
        // url::ParseError::InvalidPort; the url crate is only reachable through reqwest here.
        if e.to_string() == "invalid port number" {
            ProxyIssue::Invalid(PORT)
        } else {
            ProxyIssue::Invalid(FORMAT)
        }
    })?;
    let scheme = url.scheme();
    // SOCKS4 is checked like the others and reported unsupported only once the address itself is valid.
    let (socks, socks4) = match scheme {
        "http" | "https" => (false, false),
        "socks5" | "socks5h" => (true, false),
        "socks4" | "socks4a" => (true, true),
        _ => return Err(ProxyIssue::Invalid(SCHEME)),
    };
    let host = match url.host_str() {
        Some(h) if h.starts_with('[') && h.ends_with(']') && h.len() > 2 => {
            h[1..h.len() - 1].to_string()
        }
        Some(h) if !h.is_empty() => h.to_ascii_lowercase(),
        _ => return Err(ProxyIssue::Invalid(FORMAT)),
    };
    let port = url
        .port_or_known_default()
        .unwrap_or(if socks { 1080 } else { 80 });
    if port == 0 {
        return Err(ProxyIssue::Invalid(PORT));
    }
    if !matches!(url.path(), "" | "/") || url.query().is_some() || url.fragment().is_some() {
        return Err(ProxyIssue::Invalid(PATH));
    }
    let decode = |s: &str| {
        urlencoding::decode(s)
            .ok()
            .map(|v| v.into_owned())
            .filter(|v| !v.contains('\0'))
            .ok_or(ProxyIssue::Invalid(FORMAT))
    };
    let user = decode(url.username())?;
    let password = decode(url.password().unwrap_or(""))?;
    let auth = match (user.is_empty(), password.is_empty()) {
        (true, false) => return Err(ProxyIssue::Invalid(PASSWORD_ONLY)),
        (true, true) => None,
        _ => Some((user, password)),
    };
    if socks4 {
        return Err(ProxyIssue::Unsupported(SOCKS4));
    }
    Ok(if socks {
        WebProxy::Socks5 { host, port, auth }
    } else {
        WebProxy::Http {
            tls: scheme == "https",
            host,
            port,
            auth,
        }
    })
}

/// Settings check proxies only in the macOS desktop app; other platforms and the CLI keep their old behaviour.
pub fn settings_check_applies() -> bool {
    check_applies(
        cfg!(target_os = "macos"),
        crate::state::is_headless_cli_mode(),
    )
}

fn check_applies(macos: bool, headless_cli: bool) -> bool {
    macos && !headless_cli
}

/// Checks a changed proxy typed into Settings (macOS desktop only).
/// Err: do not save, keep the old value. Ok(note): saved; tells the user what web pages do now.
pub fn check_new_setting(raw: &str) -> Result<&'static str, &'static str> {
    decide(raw, webkit_supports_proxy())
}

fn decide(raw: &str, webkit_has_proxy_api: bool) -> Result<&'static str, &'static str> {
    match parse(raw) {
        Err(ProxyIssue::Invalid(m)) => Err(m),
        // Before macOS 14 WebKit cannot take any proxy: web pages keep the system route whatever was typed.
        Ok(WebProxy::System) if webkit_has_proxy_api => Ok(CLEARED),
        Ok(WebProxy::System) => Ok(""),
        _ if !webkit_has_proxy_api => Ok(OLD_MACOS),
        Err(ProxyIssue::Unsupported(m)) => Ok(m),
        Ok(_) => Ok(SWITCHED),
    }
}

/// Applies the proxy set in Sip to WebKit now and after every change. Desktop app only: not the headless CLI.
pub fn install() {
    #[cfg(target_os = "macos")]
    subcast_core::net::on_proxy_change(apply);
}

#[cfg(target_os = "macos")]
mod ffi {
    use std::os::raw::{c_char, c_int};

    unsafe extern "C" {
        pub fn sip_wk_proxy_supported() -> c_int;
        pub fn sip_wk_set_proxy(
            kind: c_int,
            host: *const c_char,
            port: c_int,
            user: *const c_char,
            password: *const c_char,
            wait_ms: c_int,
        ) -> c_int;
    }
}

fn webkit_supports_proxy() -> bool {
    #[cfg(target_os = "macos")]
    return unsafe { ffi::sip_wk_proxy_supported() } == 1;
    #[cfg(not(target_os = "macos"))]
    false
}

/// Longest wait for the main thread, so a save or the first request returns after WebKit has the proxy.
#[cfg(target_os = "macos")]
const APPLY_WAIT_MS: i32 = 2000;

#[cfg(target_os = "macos")]
fn apply(raw: &str) {
    use std::ffi::CString;
    let route = parse(raw).unwrap_or_else(|issue| {
        eprintln!("[sip] WebView proxy: {}", issue.message());
        WebProxy::Blocked
    });
    let (kind, host, port, auth) = match route {
        WebProxy::System => (0, String::new(), 0, None),
        WebProxy::Http {
            tls,
            host,
            port,
            auth,
        } => (if tls { 2 } else { 1 }, host, port, auth),
        WebProxy::Socks5 { host, port, auth } => (3, host, port, auth),
        WebProxy::Blocked => (4, String::new(), 0, None),
    };
    let (user, password) = auth.unwrap_or_default();
    let (Ok(host), Ok(user), Ok(password)) = (
        CString::new(host),
        CString::new(user),
        CString::new(password),
    ) else {
        return;
    };
    let rc = unsafe {
        ffi::sip_wk_set_proxy(
            kind,
            host.as_ptr(),
            port as i32,
            user.as_ptr(),
            password.as_ptr(),
            APPLY_WAIT_MS,
        )
    };
    match rc {
        -1 => eprintln!(
            "[sip] WebView proxy needs macOS 14 or later; web pages follow the system proxy"
        ),
        -3 => eprintln!("[sip] WebView proxy queued: the main thread is busy"),
        -2 => eprintln!("[sip] WebView proxy unchanged: WebKit rejected the proxy endpoint"),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn http(tls: bool, host: &str, port: u16, auth: Option<(&str, &str)>) -> WebProxy {
        WebProxy::Http {
            tls,
            host: host.into(),
            port,
            auth: auth.map(|(u, p)| (u.into(), p.into())),
        }
    }

    #[test]
    fn reads_supported_proxies() {
        assert_eq!(parse("").unwrap(), WebProxy::System);
        assert_eq!(parse("   ").unwrap(), WebProxy::System);
        assert_eq!(
            parse("127.0.0.1:7890").unwrap(),
            http(false, "127.0.0.1", 7890, None)
        );
        assert_eq!(
            parse(" http://127.0.0.1:7890/ ").unwrap(),
            http(false, "127.0.0.1", 7890, None)
        );
        assert_eq!(
            parse("HTTP://Proxy.Example:8080").unwrap(),
            http(false, "proxy.example", 8080, None)
        );
        assert_eq!(
            parse("http://proxy.example").unwrap(),
            http(false, "proxy.example", 80, None)
        );
        assert_eq!(
            parse("https://proxy.example").unwrap(),
            http(true, "proxy.example", 443, None)
        );
        assert_eq!(
            parse("http://[::1]:8080").unwrap(),
            http(false, "::1", 8080, None)
        );
        assert_eq!(
            parse("socks5h://127.0.0.1:7891").unwrap(),
            WebProxy::Socks5 {
                host: "127.0.0.1".into(),
                port: 7891,
                auth: None
            }
        );
        assert_eq!(
            parse("socks5://[::1]").unwrap(),
            WebProxy::Socks5 {
                host: "::1".into(),
                port: 1080,
                auth: None
            }
        );
    }

    #[test]
    fn decodes_credentials() {
        assert_eq!(
            parse("http://user%40corp:p%3Ass@127.0.0.1:3128").unwrap(),
            http(false, "127.0.0.1", 3128, Some(("user@corp", "p:ss")))
        );
        assert_eq!(
            parse("http://user@127.0.0.1:3128").unwrap(),
            http(false, "127.0.0.1", 3128, Some(("user", "")))
        );
        assert_eq!(
            parse("socks5://u:p@127.0.0.1:1080").unwrap(),
            WebProxy::Socks5 {
                host: "127.0.0.1".into(),
                port: 1080,
                auth: Some(("u".into(), "p".into()))
            }
        );
    }

    #[test]
    fn rejects_malformed_input_without_echoing_it() {
        let cases = [
            ("http://:s3cret@127.0.0.1:3128", PASSWORD_ONLY),
            ("http://127.0.0.1:0", PORT),
            ("http://127.0.0.1:70000", PORT),
            ("http://127.0.0.1:port", PORT),
            ("http://127.0.0.1:7890/pac", PATH),
            ("http://127.0.0.1:7890?x=1", PATH),
            ("http://127.0.0.1:7890#a", PATH),
            ("ftp://127.0.0.1:21", SCHEME),
            ("http://", FORMAT),
            ("http://127.0.0.1 :7890", FORMAT),
            ("socks5://u:s3cret%00@127.0.0.1", FORMAT),
        ];
        for (raw, want) in cases {
            let got = parse(raw).unwrap_err();
            assert_eq!(got, ProxyIssue::Invalid(want), "{raw}");
            assert!(!got.message().contains("s3cret"));
        }
    }

    #[test]
    fn socks4_is_unsupported_not_socks5() {
        for raw in ["socks4://127.0.0.1:1080", "SOCKS4A://u:p@127.0.0.1:1080"] {
            assert_eq!(
                parse(raw).unwrap_err(),
                ProxyIssue::Unsupported(SOCKS4),
                "{raw}"
            );
        }
    }

    #[test]
    fn socks4_address_is_validated_before_it_is_called_unsupported() {
        let cases = [
            ("socks4://127.0.0.1:0", ProxyIssue::Invalid(PORT)),
            ("socks4://127.0.0.1:70000", ProxyIssue::Invalid(PORT)),
            ("socks4a://127.0.0.1:1080/x", ProxyIssue::Invalid(PATH)),
            (
                "socks4://:pw@127.0.0.1:1080",
                ProxyIssue::Invalid(PASSWORD_ONLY),
            ),
            ("socks4://", ProxyIssue::Invalid(FORMAT)),
            ("socks4://127.0.0.1", ProxyIssue::Unsupported(SOCKS4)),
            (
                "socks4a://u:p@proxy.example:1080",
                ProxyIssue::Unsupported(SOCKS4),
            ),
        ];
        for (raw, want) in cases {
            assert_eq!(parse(raw).unwrap_err(), want, "{raw}");
        }
    }

    #[test]
    fn port_boundaries() {
        assert_eq!(
            parse("http://127.0.0.1:1").unwrap(),
            http(false, "127.0.0.1", 1, None)
        );
        assert_eq!(
            parse("http://127.0.0.1:65535").unwrap(),
            http(false, "127.0.0.1", 65535, None)
        );
        assert_eq!(
            parse("http://127.0.0.1:65536").unwrap_err(),
            ProxyIssue::Invalid(PORT)
        );
        assert_eq!(
            parse("https://127.0.0.1:443").unwrap(),
            http(true, "127.0.0.1", 443, None)
        );
    }

    #[test]
    fn notes_for_macos_14_and_later() {
        assert_eq!(decide("http://127.0.0.1:7890", true), Ok(SWITCHED));
        assert_eq!(decide("socks5h://127.0.0.1:7891", true), Ok(SWITCHED));
        assert_eq!(decide("", true), Ok(CLEARED));
        assert_eq!(decide("socks4://127.0.0.1:1080", true), Ok(SOCKS4));
        assert_eq!(decide("socks4://127.0.0.1:0", true), Err(PORT));
        assert_eq!(
            decide("http://:pw@127.0.0.1:3128", true),
            Err(PASSWORD_ONLY)
        );
        for note in [SWITCHED, CLEARED, SOCKS4] {
            assert!(
                note.contains("已建立的连接可能沿用原路线")
                    && note.contains("完全退出 Sip 后重新打开"),
                "{note}"
            );
        }
        assert!(
            !SOCKS4.contains("已停止联网"),
            "open connections are not claimed to be cut"
        );
    }

    #[test]
    fn older_macos_reports_the_system_route_not_a_block() {
        assert_eq!(decide("http://127.0.0.1:7890", false), Ok(OLD_MACOS));
        assert_eq!(decide("socks4://127.0.0.1:1080", false), Ok(OLD_MACOS));
        assert_eq!(decide("", false), Ok(""));
        assert_eq!(decide("socks4://127.0.0.1:0", false), Err(PORT));
        assert!(OLD_MACOS.contains("跟随系统代理") && !OLD_MACOS.contains("不再联网"));
    }

    #[test]
    fn settings_check_is_for_the_macos_desktop_only() {
        assert!(check_applies(true, false));
        assert!(
            !check_applies(true, true),
            "the headless CLI keeps the old behaviour"
        );
        assert!(
            !check_applies(false, false),
            "Windows and Linux keep the old behaviour"
        );
        assert!(!check_applies(false, true));
        assert_eq!(
            settings_check_applies(),
            cfg!(target_os = "macos"),
            "tests run outside the CLI"
        );
    }
}
