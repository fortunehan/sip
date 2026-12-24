/**
 * [INPUT]: subcast_core::net::on_proxy_change, src/macos_wk_proxy.m C ABI on macOS
 * [OUTPUT]: exports install
 * [POS]: macOS WKWebViews follow the proxy set in Sip from startup and after each change. Other platforms are untouched.
 * [PROTOCOL]: Update this header on change, then check AGENTS.md
 */

/// Applies the proxy set in Sip to WebKit now and after every change. Call once after the settings load.
pub fn install() {
    #[cfg(target_os = "macos")]
    subcast_core::net::on_proxy_change(apply);
}

#[cfg(target_os = "macos")]
fn apply(raw: &str) {
    use std::ffi::CString;
    use std::os::raw::{c_char, c_int};

    unsafe extern "C" {
        fn sip_wk_set_proxy(raw: *const c_char) -> c_int;
    }
    let Ok(value) = CString::new(raw) else {
        eprintln!("[sip] WebView proxy unchanged: the address contains a NUL byte");
        return;
    };
    // The address may carry credentials: report the outcome only.
    match unsafe { sip_wk_set_proxy(value.as_ptr()) } {
        -1 => eprintln!(
            "[sip] WebView proxy needs macOS 14 or later; web pages follow the system proxy"
        ),
        -2 => eprintln!("[sip] WebView proxy unchanged: WebKit cannot use this proxy address"),
        _ => {}
    }
}
