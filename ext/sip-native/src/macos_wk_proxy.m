/**
 * [INPUT]: WebKit (WKWebsiteDataStore.proxyConfigurations, macOS 14+) and Network (nw_proxy_config); the raw proxy string from subcast_core::net::proxy()
 * [OUTPUT]: C ABI sip_wk_set_proxy (0 applied, 1 cleared, -1 macOS older than 14, -2 unusable) and sip_wk_apply_proxy_to_store for stores Sip creates itself
 * [POS]: Routes every WKWebView on the default data store (NSH WebView, login windows, page fetches) and Sip's own non-persistent stores through the proxy set in Sip. Empty restores WebKit's system proxy handling.
 * [PROTOCOL]: Update this header on change, then check AGENTS.md
 */
#import <Foundation/Foundation.h>
#import <Network/Network.h>
#import <WebKit/WebKit.h>

// Main thread only. nil: WebKit follows the system proxy settings.
static NSArray *sip_wk_proxy_configs = nil;

// Same scheme rules as subcast_core::net: no scheme means http, socks5h/socks4/socks4a go to the SOCKS endpoint.
// Network.framework speaks SOCKS v5 only. Its proxies never fail over to a direct connection by default.
static NSArray *sip_wk_proxy_build(NSString *raw, int *rc) API_AVAILABLE(macos(14.0)) {
    NSString *trimmed = [raw stringByTrimmingCharactersInSet:NSCharacterSet.whitespaceAndNewlineCharacterSet];
    *rc = 1;
    if (trimmed.length == 0) return nil;
    if (![trimmed containsString:@"://"]) trimmed = [@"http://" stringByAppendingString:trimmed];
    NSURLComponents *url = [NSURLComponents componentsWithString:trimmed];
    NSString *scheme = url.scheme.lowercaseString;
    NSString *host = url.host;
    if ([host hasPrefix:@"["] && [host hasSuffix:@"]"]) host = [host substringWithRange:NSMakeRange(1, host.length - 2)];
    BOOL socks = [scheme hasPrefix:@"socks"];
    BOOL tls = [scheme isEqualToString:@"https"];
    if (host.length == 0 || !(socks || tls || [scheme isEqualToString:@"http"])) {
        *rc = -2;
        return nil;
    }
    NSString *port = (url.port ?: @(socks ? 1080 : tls ? 443 : 80)).stringValue;
    nw_endpoint_t endpoint = nw_endpoint_create_host(host.UTF8String, port.UTF8String);
    nw_proxy_config_t config = socks ? nw_proxy_config_create_socksv5(endpoint)
                                     : nw_proxy_config_create_http_connect(endpoint, tls ? nw_tls_create_options() : NULL);
    if (url.user.length > 0) {
        nw_proxy_config_set_username_and_password(config, url.user.UTF8String, (url.password ?: @"").UTF8String);
    }
    *rc = 0;
    return @[ config ];
}

int sip_wk_set_proxy(const char *raw) {
    if (@available(macOS 14.0, *)) {
        NSString *value = raw ? [NSString stringWithUTF8String:raw] : @"";
        if (!value) return -2;
        int rc = 0;
        NSArray *configs = sip_wk_proxy_build(value, &rc);
        if (rc < 0) return rc;
        void (^apply)(void) = ^{
            sip_wk_proxy_configs = configs;
            [WKWebsiteDataStore defaultDataStore].proxyConfigurations = configs;
        };
        if ([NSThread isMainThread]) {
            apply();
        } else {
            dispatch_async(dispatch_get_main_queue(), apply);
        }
        return rc;
    }
    return -1;
}

void sip_wk_apply_proxy_to_store(WKWebsiteDataStore *store) {
    if (@available(macOS 14.0, *)) {
        if (sip_wk_proxy_configs) store.proxyConfigurations = sip_wk_proxy_configs;
    }
}
