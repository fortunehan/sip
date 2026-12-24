/**
 * [INPUT]: WebKit (WKWebView / WKWebsiteDataStore.defaultDataStore), Network (nw_proxy_config), and sip_wk_set_proxy from ext/sip-native/src/macos_wk_proxy.m when built with -DSIP_PRODUCT
 * [OUTPUT]: One JSON line per command on stdout: loads, page text, proxy readback
 * [POS]: Test-only probe driven by scripts/test-wk-proxy.py. Loads synthetic pages from local servers only.
 * [PROTOCOL]: Update this header on change, then check AGENTS.md
 */
#import <AppKit/AppKit.h>
#import <Foundation/Foundation.h>
#import <Network/Network.h>
#import <WebKit/WebKit.h>

#ifdef SIP_PRODUCT
extern int sip_wk_set_proxy(const char *raw);
extern void sip_wk_apply_proxy_to_store(WKWebsiteDataStore *store);
#endif

static void emit(NSDictionary *obj) {
    NSData *data = [NSJSONSerialization dataWithJSONObject:obj options:NSJSONWritingSortedKeys error:nil];
    fwrite(data.bytes, 1, data.length, stdout);
    fputc('\n', stdout);
    fflush(stdout);
}

@interface Probe : NSObject <WKNavigationDelegate>
@property(nonatomic, strong) NSWindow *window;
@property(nonatomic, strong) WKWebView *web;
@property(nonatomic, copy) void (^done)(NSString *error);
@end

@implementation Probe
- (void)newView {
    [self newViewWithStore:[WKWebsiteDataStore defaultDataStore]];
}

- (void)newViewWithStore:(WKWebsiteDataStore *)store {
    if (!self.window) {
        self.window = [[NSWindow alloc] initWithContentRect:NSMakeRect(-4000, -4000, 800, 600)
                                                  styleMask:NSWindowStyleMaskBorderless
                                                    backing:NSBackingStoreBuffered
                                                      defer:NO];
    }
    WKWebViewConfiguration *cfg = [[WKWebViewConfiguration alloc] init];
    cfg.websiteDataStore = store;
    WKWebView *web = [[WKWebView alloc] initWithFrame:NSMakeRect(0, 0, 800, 600) configuration:cfg];
    web.navigationDelegate = self;
    self.window.contentView = web;
    self.web = web;
}

- (void)webView:(WKWebView *)webView didFinishNavigation:(WKNavigation *)navigation {
    if (self.done) { void (^d)(NSString *) = self.done; self.done = nil; d(nil); }
}

- (void)webView:(WKWebView *)webView didFailNavigation:(WKNavigation *)navigation withError:(NSError *)error {
    if (self.done) { void (^d)(NSString *) = self.done; self.done = nil; d(error.localizedDescription ?: @"fail"); }
}

- (void)webView:(WKWebView *)webView didFailProvisionalNavigation:(WKNavigation *)navigation withError:(NSError *)error {
    if (self.done) {
        void (^d)(NSString *) = self.done;
        self.done = nil;
        d([NSString stringWithFormat:@"%@ (%ld)", error.domain, (long)error.code]);
    }
}

// The synthetic proxies terminate TLS with a throwaway self-signed certificate.
- (void)webView:(WKWebView *)webView
    didReceiveAuthenticationChallenge:(NSURLAuthenticationChallenge *)challenge
                    completionHandler:(void (^)(NSURLSessionAuthChallengeDisposition, NSURLCredential *))completionHandler {
    if ([challenge.protectionSpace.authenticationMethod isEqualToString:NSURLAuthenticationMethodServerTrust]) {
        completionHandler(NSURLSessionAuthChallengeUseCredential,
                          [NSURLCredential credentialForTrust:challenge.protectionSpace.serverTrust]);
        return;
    }
    completionHandler(NSURLSessionAuthChallengePerformDefaultHandling, nil);
}
@end

static nw_proxy_config_t raw_config(NSArray<NSString *> *parts) API_AVAILABLE(macos(14.0)) {
    NSString *kind = parts[0];
    nw_endpoint_t ep = nw_endpoint_create_host(parts[1].UTF8String, parts[2].UTF8String);
    nw_proxy_config_t cfg = [kind isEqualToString:@"raw-socks"]
        ? nw_proxy_config_create_socksv5(ep)
        : nw_proxy_config_create_http_connect(ep, NULL);
    if (parts.count > 3) {
        for (NSString *d in [parts[3] componentsSeparatedByString:@","]) {
            if (d.length) nw_proxy_config_add_excluded_domain(cfg, d.UTF8String);
        }
    }
    return cfg;
}

static void run_main_sync(dispatch_block_t block) {
    dispatch_semaphore_t sem = dispatch_semaphore_create(0);
    dispatch_async(dispatch_get_main_queue(), ^{ block(); dispatch_semaphore_signal(sem); });
    dispatch_semaphore_wait(sem, DISPATCH_TIME_FOREVER);
}

static void run_commands(Probe *probe, NSArray<NSString *> *lines) {
    for (NSString *rawLine in lines) {
        NSString *line = [rawLine stringByTrimmingCharactersInSet:NSCharacterSet.whitespaceCharacterSet];
        if (line.length == 0 || [line hasPrefix:@"#"]) continue;
        NSArray<NSString *> *parts = [line componentsSeparatedByString:@" "];
        NSString *cmd = parts[0];
        if ([cmd isEqualToString:@"step"]) {
            emit(@{@"step": [line substringFromIndex:5]});
        } else if ([cmd isEqualToString:@"newview"]) {
            run_main_sync(^{ [probe newView]; });
            emit(@{@"cmd": @"newview"});
        } else if ([cmd isEqualToString:@"sleep"]) {
            usleep((useconds_t)(parts[1].intValue * 1000));
        } else if ([cmd hasPrefix:@"raw-"]) {
            run_main_sync(^{
                WKWebsiteDataStore *store = [WKWebsiteDataStore defaultDataStore];
                if ([cmd isEqualToString:@"raw-none"]) {
                    store.proxyConfigurations = @[];
                } else {
                    store.proxyConfigurations = @[ raw_config(parts) ];
                }
            });
            emit(@{@"cmd": line});
#ifdef SIP_PRODUCT
        } else if ([cmd isEqualToString:@"apply"]) {
            __block int rc = 0;
            NSString *arg = parts.count > 1 ? parts[1] : @"";
            if ([arg isEqualToString:@"-"]) arg = @"";
            // Off the main thread, as Rust calls it from a settings worker.
            rc = sip_wk_set_proxy(arg.UTF8String);
            run_main_sync(^{});
            emit(@{@"cmd": @"apply", @"rc": @(rc)});
        } else if ([cmd isEqualToString:@"newview-ephemeral"]) {
            // As macos_pdf.m and macos_video_render.m build their stores.
            run_main_sync(^{
                WKWebsiteDataStore *store = [WKWebsiteDataStore nonPersistentDataStore];
                sip_wk_apply_proxy_to_store(store);
                [probe newViewWithStore:store];
            });
            emit(@{@"cmd": @"newview-ephemeral"});
#endif
        } else if ([cmd isEqualToString:@"readback"]) {
            __block NSUInteger n = 0;
            run_main_sync(^{ n = [WKWebsiteDataStore defaultDataStore].proxyConfigurations.count; });
            emit(@{@"readback": @(n)});
        } else if ([cmd isEqualToString:@"load"]) {
            NSString *url = parts[1];
            double timeout = parts.count > 2 ? parts[2].doubleValue : 8.0;
            dispatch_semaphore_t sem = dispatch_semaphore_create(0);
            __block NSString *err = nil;
            run_main_sync(^{
                probe.done = ^(NSString *e) { err = e; dispatch_semaphore_signal(sem); };
                [probe.web loadRequest:[NSURLRequest requestWithURL:[NSURL URLWithString:url]
                                                        cachePolicy:NSURLRequestReloadIgnoringLocalCacheData
                                                    timeoutInterval:timeout]];
            });
            long timedOut = dispatch_semaphore_wait(sem, dispatch_time(DISPATCH_TIME_NOW, (int64_t)((timeout + 2) * NSEC_PER_SEC)));
            if (timedOut) {
                run_main_sync(^{ probe.done = nil; [probe.web stopLoading]; });
                err = @"timeout";
            }
            // Pages with subresources set their title to "done ..." once every request settled.
            __block NSString *title = @"";
            __block NSString *text = @"";
            for (int i = 0; i < 40 && !err; i++) {
                dispatch_semaphore_t js = dispatch_semaphore_create(0);
                run_main_sync(^{
                    [probe.web evaluateJavaScript:@"document.title + '\\n' + (document.body ? document.body.innerText : '')"
                                completionHandler:^(id result, NSError *error) {
                                    NSString *s = [result isKindOfClass:NSString.class] ? result : @"";
                                    NSRange nl = [s rangeOfString:@"\n"];
                                    title = nl.location == NSNotFound ? s : [s substringToIndex:nl.location];
                                    text = nl.location == NSNotFound ? @"" : [s substringFromIndex:nl.location + 1];
                                    dispatch_semaphore_signal(js);
                                }];
                });
                dispatch_semaphore_wait(js, dispatch_time(DISPATCH_TIME_NOW, 3 * NSEC_PER_SEC));
                if (![title hasPrefix:@"wait"]) break;
                usleep(150 * 1000);
            }
            NSMutableDictionary *out = [@{@"load": url, @"ok": @(err == nil), @"title": title ?: @"", @"text": text ?: @""} mutableCopy];
            if (err) out[@"error"] = err;
            emit(out);
        } else {
            emit(@{@"unknown": line});
        }
    }
}

int main(int argc, const char *argv[]) {
    @autoreleasepool {
        if (argc < 2) {
            fprintf(stderr, "usage: wk-proxy-probe <commands-file>\n");
            return 2;
        }
        if (@available(macOS 14.0, *)) {
        } else {
            emit(@{@"unsupported": @"macOS 14 or later is required"});
            return 3;
        }
        NSString *script = [NSString stringWithContentsOfFile:@(argv[1]) encoding:NSUTF8StringEncoding error:nil];
        NSArray<NSString *> *lines = [script componentsSeparatedByString:@"\n"];
        NSApplication *app = [NSApplication sharedApplication];
        [app setActivationPolicy:NSApplicationActivationPolicyProhibited];
        Probe *probe = [Probe new];
        [probe newView];
        dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
            run_commands(probe, lines);
            dispatch_async(dispatch_get_main_queue(), ^{ exit(0); });
        });
        [app run];
    }
    return 0;
}
