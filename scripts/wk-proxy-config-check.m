/**
 * [INPUT]: ext/sip-native/src/macos_wk_proxy.m (linked in), WebKit WKWebsiteDataStore, Network nw_proxy_config descriptions
 * [OUTPUT]: One JSON line per check, exit 1 when any check fails
 * [POS]: Offline check driven by scripts/test-wk-proxy-config.py. No web view, no page load, no connection.
 * [PROTOCOL]: Update this header on change, then check AGENTS.md
 */
#import <AppKit/AppKit.h>
#import <Foundation/Foundation.h>
#import <WebKit/WebKit.h>

extern int sip_wk_proxy_supported(void);
extern int sip_wk_set_proxy(int kind, const char *host, int port, const char *user, const char *password, int wait_ms);
extern void sip_wk_apply_proxy_to_store(WKWebsiteDataStore *store);

static int failures = 0;

static void check(NSString *name, BOOL ok, NSString *detail) {
    if (!ok) failures++;
    NSDictionary *row = @{@"check": name, @"ok": @(ok), @"detail": detail ?: @""};
    NSData *data = [NSJSONSerialization dataWithJSONObject:row options:NSJSONWritingSortedKeys error:nil];
    fwrite(data.bytes, 1, data.length, stdout);
    fputc('\n', stdout);
    fflush(stdout);
}

static void on_main(dispatch_block_t block) {
    dispatch_sync(dispatch_get_main_queue(), block);
}

static NSString *describe(NSArray *configs) {
    if (configs.count == 0) return @"system";
    NSMutableArray *parts = [NSMutableArray array];
    for (id c in configs) [parts addObject:[c description]];
    return [parts componentsJoinedByString:@" | "];
}

static NSString *default_store(void) {
    __block NSString *out = nil;
    on_main(^{ out = describe([WKWebsiteDataStore defaultDataStore].proxyConfigurations); });
    return out;
}

static void run_checks(void) API_AVAILABLE(macos(14.0)) {
    check(@"supported-on-this-macos", sip_wk_proxy_supported() == 1, nil);
    check(@"starts-on-system", [default_store() isEqualToString:@"system"], default_store());

    int rc = sip_wk_set_proxy(1, "127.0.0.1", 7890, "user", "pass", 2000);
    NSString *now = default_store();
    BOOL applied = rc == 0 && [now isEqualToString:@"http_connect Proxy: 127.0.0.1:7890"];
    check(@"http-applied-before-return", applied, [NSString stringWithFormat:@"rc=%d %@", rc, now]);
    check(@"credentials-not-in-description", ![now containsString:@"pass"] && ![now containsString:@"user"], now);
    if (applied) {
        rc = sip_wk_set_proxy(0, "", 0, "", "", 2000);
        now = default_store();
        check(@"clear-after-applied-returns-to-system", rc == 0 && [now isEqualToString:@"system"],
              [NSString stringWithFormat:@"rc=%d %@", rc, now]);
    } else {
        check(@"clear-after-applied-returns-to-system", NO, @"skipped: the proxy never took effect");
    }

    struct { int kind; const char *host; int port; NSString *want; } routes[] = {
        {2, "::1", 8443, @"http_connect Proxy: ::1.8443"},
        {3, "proxy.example", 1080, @"socksv5 Proxy: proxy.example:1080"},
        {4, "", 0, @"http_connect Proxy: 127.0.0.1:0"},
    };
    for (size_t i = 0; i < sizeof routes / sizeof routes[0]; i++) {
        rc = sip_wk_set_proxy(routes[i].kind, routes[i].host, routes[i].port, "", "", 2000);
        now = default_store();
        check([NSString stringWithFormat:@"kind-%d-config", routes[i].kind],
              rc == 0 && [now isEqualToString:routes[i].want], [NSString stringWithFormat:@"rc=%d %@", rc, now]);
    }

    int bad1 = sip_wk_set_proxy(1, "", 7890, "", "", 2000);
    int bad2 = sip_wk_set_proxy(1, "127.0.0.1", 70000, "", "", 2000);
    int bad3 = sip_wk_set_proxy(9, "127.0.0.1", 7890, "", "", 2000);
    now = default_store();
    check(@"bad-arguments-change-nothing",
          bad1 == -2 && bad2 == -2 && bad3 == -2 && [now isEqualToString:@"http_connect Proxy: 127.0.0.1:0"],
          [NSString stringWithFormat:@"%d %d %d %@", bad1, bad2, bad3, now]);

    // A request queued behind a busy main thread must not overwrite a newer one made on the main thread.
    dispatch_semaphore_t queued = dispatch_semaphore_create(0);
    dispatch_semaphore_t mainDone = dispatch_semaphore_create(0);
    __block int mainRc = 99;
    dispatch_async(dispatch_get_main_queue(), ^{
        dispatch_semaphore_wait(queued, dispatch_time(DISPATCH_TIME_NOW, 5 * NSEC_PER_SEC));
        mainRc = sip_wk_set_proxy(1, "127.0.0.1", 2222, "", "", 0);
        dispatch_semaphore_signal(mainDone);
    });
    int workerRc = sip_wk_set_proxy(1, "127.0.0.1", 1111, "", "", 50);
    dispatch_semaphore_signal(queued);
    dispatch_semaphore_wait(mainDone, DISPATCH_TIME_FOREVER);
    now = default_store();
    check(@"busy-main-returns-queued", workerRc == -3, [NSString stringWithFormat:@"rc=%d", workerRc]);
    check(@"newest-request-wins", mainRc == 0 && [now isEqualToString:@"http_connect Proxy: 127.0.0.1:2222"], now);

    __block NSString *sameTurn = nil;
    on_main(^{
        sip_wk_set_proxy(3, "127.0.0.1", 7891, "", "", 0);
        sameTurn = describe([WKWebsiteDataStore defaultDataStore].proxyConfigurations);
    });
    check(@"main-thread-call-applies-at-once", [sameTurn isEqualToString:@"socksv5 Proxy: 127.0.0.1:7891"], sameTurn);

    // Sip's own non-persistent stores copy the proxy once, when created.
    __block NSString *first = nil, *firstLater = nil, *second = nil, *afterClear = nil;
    __block WKWebsiteDataStore *kept = nil;
    on_main(^{
        kept = [WKWebsiteDataStore nonPersistentDataStore];
        sip_wk_apply_proxy_to_store(kept);
        first = describe(kept.proxyConfigurations);
    });
    sip_wk_set_proxy(1, "127.0.0.1", 3128, "", "", 2000);
    on_main(^{
        firstLater = describe(kept.proxyConfigurations);
        WKWebsiteDataStore *next = [WKWebsiteDataStore nonPersistentDataStore];
        sip_wk_apply_proxy_to_store(next);
        second = describe(next.proxyConfigurations);
    });
    sip_wk_set_proxy(0, "", 0, "", "", 2000);
    on_main(^{
        WKWebsiteDataStore *next = [WKWebsiteDataStore nonPersistentDataStore];
        sip_wk_apply_proxy_to_store(next);
        afterClear = describe(next.proxyConfigurations);
    });
    check(@"ephemeral-store-copies-at-creation", [first isEqualToString:@"socksv5 Proxy: 127.0.0.1:7891"], first);
    check(@"ephemeral-store-keeps-its-copy", [firstLater isEqualToString:first], firstLater);
    check(@"next-ephemeral-store-gets-new-proxy", [second isEqualToString:@"http_connect Proxy: 127.0.0.1:3128"], second);
    check(@"ephemeral-store-after-clear-is-system", [afterClear isEqualToString:@"system"], afterClear);
}

int main(void) {
    @autoreleasepool {
        if (@available(macOS 14.0, *)) {
            NSApplication *app = [NSApplication sharedApplication];
            [app setActivationPolicy:NSApplicationActivationPolicyProhibited];
            dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
                run_checks();
                dispatch_async(dispatch_get_main_queue(), ^{ exit(failures ? 1 : 0); });
            });
            [app run];
        } else {
            check(@"supported-on-this-macos", sip_wk_proxy_supported() == 0, @"older than macOS 14: nothing to apply");
            check(@"older-macos-reports-unsupported", sip_wk_set_proxy(1, "127.0.0.1", 7890, "", "", 0) == -1, nil);
            return failures ? 1 : 0;
        }
    }
    return 0;
}
