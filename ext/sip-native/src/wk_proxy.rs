/**
 * [INPUT]: subcast_core::ops::get_settings (the saved proxy), state::is_headless_cli_mode, reqwest::Url, urlencoding, src/macos_wk_proxy.m C ABI on macOS
 * [OUTPUT]: exports install, sync, status, saved_intent, check_new_setting, settings_check_applies, SAVE_ORDER, parse, WebProxy, ProxyIssue, Applied
 * [POS]: macOS desktop only: WKWebViews follow the proxy saved in Sip's settings (not the HTTP client's), applied after the write in save order. Settings show the actual WebKit outcome. Other platforms and the CLI are untouched.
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
const SOCKS4: &str = "网页视图不支持 SOCKS4/SOCKS4a 代理。";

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

/// The WebView proxy follows Sip's settings only in the macOS desktop app; other platforms and the CLI keep their old behaviour.
pub fn settings_check_applies() -> bool {
    check_applies(
        cfg!(target_os = "macos"),
        crate::state::is_headless_cli_mode(),
    )
}

fn check_applies(macos: bool, headless_cli: bool) -> bool {
    macos && !headless_cli
}

/// The proxy the user explicitly saved: `None` when the field is missing or blank.
pub fn saved_intent(settings: &serde_json::Value) -> Option<&str> {
    settings["proxy"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// Checks a changed proxy before Settings write anything. Err: keep the old value.
/// SOCKS4 is saved: Sip's own requests can use it; web pages get no route.
pub fn check_new_setting(raw: &str) -> Result<(), &'static str> {
    match parse(raw) {
        Err(ProxyIssue::Invalid(m)) => Err(m),
        _ => Ok(()),
    }
}

/// What WebKit did with a route.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Applied {
    Applied,
    /// Handed to the main thread, which was still busy when the wait ended.
    Queued,
    /// WebKit refused the endpoint; it keeps its previous configuration.
    Rejected,
    /// Older than macOS 14: WebKit follows the system proxy.
    UnsupportedOs,
}

type Applier = fn(&WebProxy) -> Applied;
static APPLIER: std::sync::RwLock<Applier> = std::sync::RwLock::new(webkit_apply);
static STATUS: std::sync::Mutex<Option<serde_json::Value>> = std::sync::Mutex::new(None);
/// Held across "write the settings, then apply them", so WebKit sees saves in the order they were written.
pub static SAVE_ORDER: std::sync::Mutex<()> = std::sync::Mutex::new(());

const BOUNDARY: &str = "已建立的连接可能沿用原路线，完全退出 Sip 后重新打开即可全部切换。网页导出从下一次导出开始使用。";

/// Applies the saved intent to WebKit and records the outcome Settings show. `changed`: the user just saved it.
pub fn sync(intent: Option<&str>, changed: bool) -> serde_json::Value {
    let (route, reason) = match intent.map(parse) {
        None | Some(Ok(WebProxy::System)) => (WebProxy::System, None),
        Some(Ok(route)) => (route, None),
        Some(Err(issue)) => (WebProxy::Blocked, Some(issue.message())),
    };
    let applier = *APPLIER.read().unwrap_or_else(|e| e.into_inner());
    let outcome = applier(&route);
    let status = describe(&route, reason, outcome, changed);
    *STATUS.lock().unwrap_or_else(|e| e.into_inner()) = Some(status.clone());
    status
}

/// The last outcome, for the Settings page.
pub fn status() -> Option<serde_json::Value> {
    STATUS.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

fn describe(
    route: &WebProxy,
    reason: Option<&str>,
    outcome: Applied,
    changed: bool,
) -> serde_json::Value {
    let boundary = if changed { BOUNDARY } else { "" };
    let (state, message) = match (outcome, route) {
        (Applied::UnsupportedOs, WebProxy::System) => {
            ("system", "网页视图跟随系统代理。".to_string())
        }
        (Applied::UnsupportedOs, _) => (
            "unsupportedOs",
            "网页视图需要 macOS 14 或更高版本才能使用 Sip 的代理，目前跟随系统代理。".to_string(),
        ),
        (Applied::Queued, _) => (
            "queued",
            "代理已保存，网页视图尚未应用：主线程正忙，空闲后自动应用。".to_string(),
        ),
        (Applied::Rejected, _) => (
            "rejected",
            "代理已保存，但网页视图拒绝了这个地址，仍保持之前的设置。".to_string(),
        ),
        (Applied::Applied, WebProxy::System) => (
            "system",
            format!("网页视图的新连接跟随系统代理。{boundary}"),
        ),
        (Applied::Applied, WebProxy::Blocked) => (
            "blocked",
            format!(
                "网页视图无法使用已保存的代理：{}网页视图没有改用系统代理，请修改或清空代理地址。{boundary}",
                reason.unwrap_or("")
            ),
        ),
        (Applied::Applied, _) => (
            "proxy",
            format!("网页视图的新连接使用 Sip 的代理。{boundary}"),
        ),
    };
    serde_json::json!({ "state": state, "message": message.trim_end() })
}

/// At startup (desktop app only, not the headless CLI): applies the proxy saved in the settings, not the one
/// the HTTP client could build, so a saved address WebKit cannot use never falls back to the system proxy.
pub fn install(ctx: &subcast_core::ctx::CoreCtx) {
    if !settings_check_applies() {
        return;
    }
    let settings = subcast_core::ops::get_settings(ctx).unwrap_or(serde_json::Value::Null);
    sync(saved_intent(&settings), false);
}

#[cfg(test)]
pub(crate) fn set_applier(applier: Applier) {
    *APPLIER.write().unwrap_or_else(|e| e.into_inner()) = applier;
}

#[cfg(target_os = "macos")]
mod ffi {
    use std::os::raw::{c_char, c_int};

    unsafe extern "C" {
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

/// Longest wait for the main thread, so a save or the first request returns after WebKit has the proxy.
#[cfg(target_os = "macos")]
const APPLY_WAIT_MS: i32 = 2000;

#[cfg(target_os = "macos")]
fn webkit_apply(route: &WebProxy) -> Applied {
    use std::ffi::CString;
    let none = (String::new(), String::new());
    let (kind, host, port, auth) = match route {
        WebProxy::System => (0, "", 0, &none),
        WebProxy::Http {
            tls,
            host,
            port,
            auth,
        } => (
            if *tls { 2 } else { 1 },
            host.as_str(),
            *port,
            auth.as_ref().unwrap_or(&none),
        ),
        WebProxy::Socks5 { host, port, auth } => {
            (3, host.as_str(), *port, auth.as_ref().unwrap_or(&none))
        }
        WebProxy::Blocked => (4, "", 0, &none),
    };
    let (Ok(host), Ok(user), Ok(password)) = (
        CString::new(host),
        CString::new(auth.0.as_str()),
        CString::new(auth.1.as_str()),
    ) else {
        return Applied::Rejected;
    };
    match unsafe {
        ffi::sip_wk_set_proxy(
            kind,
            host.as_ptr(),
            port as i32,
            user.as_ptr(),
            password.as_ptr(),
            APPLY_WAIT_MS,
        )
    } {
        0 => Applied::Applied,
        -1 => Applied::UnsupportedOs,
        -3 => Applied::Queued,
        _ => Applied::Rejected,
    }
}

#[cfg(not(target_os = "macos"))]
fn webkit_apply(_: &WebProxy) -> Applied {
    Applied::UnsupportedOs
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
