/**
 * [INPUT]: WebKit (WKWebsiteDataStore.proxyConfigurations, macOS 14+) and Network (nw_proxy_config); a route already checked by wk_proxy.rs
 * [OUTPUT]: C ABI sip_wk_proxy_supported, sip_wk_set_proxy (0 applied, -1 macOS older than 14, -2 bad arguments, -3 still queued after wait_ms), sip_wk_apply_proxy_to_store
 * [POS]: Routes every WKWebView on the default data store (NSH WebView, login windows, page fetches) through the proxy set in Sip. Kind 0 restores WebKit's system handling. The newest request always wins, whatever order main-queue blocks run in.
 * [PROTOCOL]: Update this header on change, then check AGENTS.md
 */
#import <Foundation/Foundation.h>
#import <Network/Network.h>
#import <WebKit/WebKit.h>
#include <os/lock.h>

enum { SIP_WK_SYSTEM = 0, SIP_WK_HTTP = 1, SIP_WK_HTTPS = 2, SIP_WK_SOCKS5 = 3, SIP_WK_BLOCKED = 4 };

// Main thread only: what the default store holds, copied into the stores Sip creates.
static NSArray *sip_wk_proxy_applied = nil;
// Newest request from any thread.
static os_unfair_lock sip_wk_proxy_lock = OS_UNFAIR_LOCK_INIT;
static NSArray *sip_wk_proxy_latest = nil;

int sip_wk_proxy_supported(void) {
    if (@available(macOS 14.0, *)) return 1;
    return 0;
}

static void sip_wk_proxy_apply_latest(void) API_AVAILABLE(macos(14.0)) {
    os_unfair_lock_lock(&sip_wk_proxy_lock);
    NSArray *configs = sip_wk_proxy_latest;
    os_unfair_lock_unlock(&sip_wk_proxy_lock);
    sip_wk_proxy_applied = configs;
    [WKWebsiteDataStore defaultDataStore].proxyConfigurations = configs;
}

// Blocked: a proxy endpoint no connection can be made to. WebKit never fails over to a direct route.
static NSArray *sip_wk_proxy_build(int kind, const char *host, int port, const char *user, const char *password)
    API_AVAILABLE(macos(14.0)) {
    if (kind == SIP_WK_SYSTEM) return nil;
    if (kind == SIP_WK_BLOCKED) {
        nw_endpoint_t nowhere = nw_endpoint_create_host("127.0.0.1", "0");
        return @[ nw_proxy_config_create_http_connect(nowhere, NULL) ];
    }
    if (!host || !host[0] || port < 1 || port > 65535) return nil;
    nw_endpoint_t endpoint = nw_endpoint_create_host(host, [@(port) stringValue].UTF8String);
    if (!endpoint) return nil;
    nw_proxy_config_t config = kind == SIP_WK_SOCKS5
        ? nw_proxy_config_create_socksv5(endpoint)
        : nw_proxy_config_create_http_connect(endpoint, kind == SIP_WK_HTTPS ? nw_tls_create_options() : NULL);
    if (user && user[0]) nw_proxy_config_set_username_and_password(config, user, password ? password : "");
    return @[ config ];
}

int sip_wk_set_proxy(int kind, const char *host, int port, const char *user, const char *password, int wait_ms) {
    if (@available(macOS 14.0, *)) {
        if (kind < SIP_WK_SYSTEM || kind > SIP_WK_BLOCKED) return -2;
        NSArray *configs = sip_wk_proxy_build(kind, host, port, user, password);
        if (kind != SIP_WK_SYSTEM && !configs) return -2;
        os_unfair_lock_lock(&sip_wk_proxy_lock);
        sip_wk_proxy_latest = configs;
        os_unfair_lock_unlock(&sip_wk_proxy_lock);
        if ([NSThread isMainThread]) {
            sip_wk_proxy_apply_latest();
            return 0;
        }
        // Wait so the caller (startup, a settings save) returns after WebKit has the proxy. Never wait forever:
        // the main thread may itself be waiting on this thread.
        dispatch_semaphore_t done = dispatch_semaphore_create(0);
        dispatch_async(dispatch_get_main_queue(), ^{
            sip_wk_proxy_apply_latest();
            dispatch_semaphore_signal(done);
        });
        long timedOut = dispatch_semaphore_wait(done, dispatch_time(DISPATCH_TIME_NOW, (int64_t)MAX(wait_ms, 0) * NSEC_PER_MSEC));
        return timedOut ? -3 : 0;
    }
    return -1;
}

// Non-persistent stores take a copy when created; a later change reaches the next store, not this one.
void sip_wk_apply_proxy_to_store(WKWebsiteDataStore *store) {
    if (@available(macOS 14.0, *)) {
        if (sip_wk_proxy_applied) store.proxyConfigurations = sip_wk_proxy_applied;
    }
}
