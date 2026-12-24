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
pub const SOCKS4: &str = "Sip 的网页视图不支持 SOCKS4/SOCKS4a 代理。代理已保存，音视频等其他请求照常使用它；网页、登录窗口和网页导出已停止联网（本机内容除外）。请改用 HTTP 或 SOCKS5 代理。";
pub const OLD_MACOS: &str = "代理已保存。网页、登录窗口和网页导出需要 macOS 14 或更高版本才能使用它，在此之前仍跟随系统代理。";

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
    let socks = match scheme {
        "http" | "https" => false,
        "socks5" | "socks5h" => true,
        "socks4" | "socks4a" => return Err(ProxyIssue::Unsupported(SOCKS4)),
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

/// Checks a proxy typed into Settings before it is saved.
/// Err: do not save, keep the old value. Ok(Some(note)): save, and tell the user what web pages will do.
pub fn check_new_setting(raw: &str) -> Result<Option<&'static str>, &'static str> {
    if !cfg!(target_os = "macos") {
        return Ok(None);
    }
    match parse(raw) {
        Err(ProxyIssue::Invalid(m)) => Err(m),
        Err(ProxyIssue::Unsupported(m)) => Ok(Some(m)),
        Ok(WebProxy::System) => Ok(None),
        Ok(_) if !webkit_supports_proxy() => Ok(Some(OLD_MACOS)),
        Ok(_) => Ok(None),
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
    fn settings_check_follows_the_platform() {
        let bad = check_new_setting("http://:pw@127.0.0.1:3128");
        let socks4 = check_new_setting("socks4://127.0.0.1:1080");
        assert_eq!(check_new_setting(""), Ok(None));
        if cfg!(target_os = "macos") {
            assert_eq!(bad, Err(PASSWORD_ONLY));
            assert_eq!(socks4, Ok(Some(SOCKS4)));
        } else {
            assert_eq!(bad, Ok(None));
            assert_eq!(socks4, Ok(None));
        }
    }
}
