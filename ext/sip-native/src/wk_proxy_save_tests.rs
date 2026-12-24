/**
 * [INPUT]: media::save_unified_settings, wk_proxy (install, status, set_applier), test_state::make_offline_test_state, subcast_core::ops
 * [OUTPUT]: macOS-only tests of the saved-proxy flow with a real temporary SQLite and a recorded WebKit outcome
 * [POS]: No WebKit, no network: the applier is replaced by a recorder that also reads what was saved at apply time.
 * [PROTOCOL]: Update this header on change, then check AGENTS.md
 */
use crate::media::save_unified_settings;
use crate::state::SipState;
use crate::test_state::make_offline_test_state;
use crate::wk_proxy::{self, Applied, WebProxy};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex, MutexGuard};
use subcast_core::ctx::CoreCtx;

static LOCK: Mutex<()> = Mutex::new(());
/// (route WebKit was given, proxy saved in SQLite at that moment)
static CALLS: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());
static NEXT: Mutex<Applied> = Mutex::new(Applied::Applied);
static CTX: Mutex<Option<Arc<CoreCtx>>> = Mutex::new(None);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn summary(route: &WebProxy) -> String {
    match route {
        WebProxy::System => "system".into(),
        WebProxy::Blocked => "blocked".into(),
        WebProxy::Http {
            tls, host, port, ..
        } => format!("{}://{host}:{port}", if *tls { "https" } else { "http" }),
        WebProxy::Socks5 { host, port, .. } => format!("socks5://{host}:{port}"),
    }
}

fn recorder(route: &WebProxy) -> Applied {
    let saved = lock(&CTX)
        .as_ref()
        .map(|ctx| stored(ctx).unwrap_or_else(|| "<none>".into()))
        .unwrap_or_default();
    lock(&CALLS).push((summary(route), saved));
    *lock(&NEXT)
}

fn stored(ctx: &CoreCtx) -> Option<String> {
    subcast_core::ops::get_settings(ctx).unwrap()["proxy"]
        .as_str()
        .map(str::to_string)
}

struct Env {
    _guard: MutexGuard<'static, ()>,
    _tmp: tempfile::TempDir,
    state: Arc<SipState>,
}

fn env() -> Env {
    let guard = lock(&LOCK);
    let tmp = tempfile::tempdir().unwrap();
    let state = Arc::new(make_offline_test_state(tmp.path()));
    *lock(&CTX) = Some(state.subcast.clone());
    lock(&CALLS).clear();
    *lock(&NEXT) = Applied::Applied;
    wk_proxy::set_applier(recorder);
    Env {
        _guard: guard,
        _tmp: tmp,
        state,
    }
}

fn calls() -> Vec<(String, String)> {
    lock(&CALLS).clone()
}

fn save(state: &SipState, payload: Value) -> anyhow::Result<Value> {
    save_unified_settings(state, &payload)
}

fn webview_state(resp: &Value) -> &str {
    resp["webviewProxy"]["state"].as_str().unwrap_or("")
}

#[test]
fn partial_save_keeps_the_saved_proxy() {
    let e = env();
    let resp = save(
        &e.state,
        json!({"subcast": {"proxy": "http://127.0.0.1:7890"}}),
    )
    .unwrap();
    assert_eq!(
        calls(),
        vec![(
            "http://127.0.0.1:7890".into(),
            "http://127.0.0.1:7890".into()
        )]
    );
    assert_eq!(webview_state(&resp), "proxy");
    // BookLookupSettings sends only the engine.
    let resp = save(
        &e.state,
        json!({"subcast": {"freeTranslateEngine": "google"}}),
    )
    .unwrap();
    let saved = subcast_core::ops::get_settings(&e.state.subcast).unwrap();
    assert_eq!(saved["proxy"], "http://127.0.0.1:7890");
    assert_eq!(saved["freeTranslateEngine"], "google");
    assert_eq!(
        calls().len(),
        1,
        "a save without the field does not touch WebKit"
    );
    assert!(resp.get("proxyNotice").is_none());
    assert_eq!(webview_state(&resp), "proxy");
}

#[test]
fn only_an_explicit_empty_value_restores_the_system_proxy() {
    let e = env();
    save(
        &e.state,
        json!({"subcast": {"proxy": "socks5://127.0.0.1:7891"}}),
    )
    .unwrap();
    let resp = save(&e.state, json!({"subcast": {"proxy": ""}})).unwrap();
    assert_eq!(
        calls().last().unwrap(),
        &("system".to_string(), String::new())
    );
    assert_eq!(stored(&e.state.subcast).as_deref(), Some(""));
    assert_eq!(webview_state(&resp), "system");
    assert!(
        resp["proxyNotice"]
            .as_str()
            .unwrap()
            .contains("跟随系统代理")
    );
}

#[test]
fn unchanged_proxy_is_not_applied_again() {
    let e = env();
    save(
        &e.state,
        json!({"subcast": {"proxy": "http://127.0.0.1:7890"}}),
    )
    .unwrap();
    save(
        &e.state,
        json!({"subcast": {"proxy": " http://127.0.0.1:7890 ", "asrProofread": true}}),
    )
    .unwrap();
    assert_eq!(calls().len(), 1);
}

#[test]
fn invalid_change_writes_nothing_and_does_not_echo_credentials() {
    let e = env();
    save(
        &e.state,
        json!({"subcast": {"proxy": "http://127.0.0.1:7890"}}),
    )
    .unwrap();
    let before = subcast_core::ops::get_settings(&e.state.subcast).unwrap();
    let n = calls().len();
    for bad in [
        "http://u:s3cret@127.0.0.1:70000",
        "http://:s3cret@127.0.0.1:3128",
        "ftp://u:s3cret@127.0.0.1:21",
    ] {
        let err = save(
            &e.state,
            json!({"subcast": {"proxy": bad, "freeTranslateEngine": "google"}}),
        )
        .unwrap_err();
        assert!(!format!("{err:#}").contains("s3cret"), "{err:#}");
    }
    assert_eq!(
        subcast_core::ops::get_settings(&e.state.subcast).unwrap(),
        before
    );
    assert_eq!(calls().len(), n);
}

#[test]
fn a_saved_address_webkit_cannot_use_stays_blocked_at_startup() {
    let e = env();
    // An old library: the address was saved before Settings checked it. The HTTP client could not build it.
    let legacy = "http://u:s3cret@127.0.0.1:70000";
    subcast_core::ops::set_settings(
        &e.state.subcast,
        &json!({"proxy": legacy, "freeTranslateEngine": "auto"}),
    )
    .unwrap();
    wk_proxy::install(&e.state.subcast);
    assert_eq!(calls(), vec![("blocked".into(), legacy.into())]);
    let status = wk_proxy::status().unwrap();
    assert_eq!(status["state"], "blocked");
    let message = status["message"].as_str().unwrap();
    assert!(
        message.contains("没有改用系统代理") && !message.contains("s3cret"),
        "{message}"
    );

    // Other settings still save, keep the address, and leave WebKit as it is.
    let resp = save(
        &e.state,
        json!({"subcast": {"freeTranslateEngine": "google"}}),
    )
    .unwrap();
    assert_eq!(stored(&e.state.subcast).as_deref(), Some(legacy));
    assert_eq!(calls().len(), 1);
    assert_eq!(webview_state(&resp), "blocked");
    // Saving the Settings page with the same address unchanged is not refused either.
    save(
        &e.state,
        json!({"subcast": {"proxy": legacy, "freeTranslateEngine": "auto"}}),
    )
    .unwrap();
    assert_eq!(calls().len(), 1);
}

#[test]
fn socks4_is_saved_and_web_pages_get_no_route() {
    let e = env();
    let resp = save(
        &e.state,
        json!({"subcast": {"proxy": "socks4://127.0.0.1:1080"}}),
    )
    .unwrap();
    assert_eq!(
        stored(&e.state.subcast).as_deref(),
        Some("socks4://127.0.0.1:1080")
    );
    assert_eq!(calls().last().unwrap().0, "blocked");
    assert_eq!(webview_state(&resp), "blocked");
    assert!(resp["proxyNotice"].as_str().unwrap().contains("SOCKS4"));
}

#[test]
fn a_failed_write_switches_nothing() {
    let e = env();
    save(
        &e.state,
        json!({"subcast": {"proxy": "http://127.0.0.1:7890"}}),
    )
    .unwrap();
    let status = wk_proxy::status();
    e.state
        .subcast
        .db
        .lock()
        .execute_batch("CREATE TRIGGER no_write BEFORE INSERT ON settings BEGIN SELECT RAISE(ABORT, 'disk full'); END;")
        .unwrap();
    assert!(
        save(
            &e.state,
            json!({"subcast": {"proxy": "http://127.0.0.1:8080"}})
        )
        .is_err()
    );
    assert_eq!(calls().len(), 1, "WebKit untouched");
    assert_eq!(wk_proxy::status(), status);
    assert_ne!(
        subcast_core::net::proxy(),
        "http://127.0.0.1:8080",
        "Sip's own route untouched"
    );
    assert_eq!(
        stored(&e.state.subcast).as_deref(),
        Some("http://127.0.0.1:7890")
    );
}

#[test]
fn messages_follow_what_webkit_did() {
    let e = env();
    let cases = [
        (Applied::Queued, "queued", "尚未应用"),
        (Applied::Rejected, "rejected", "拒绝"),
        (Applied::UnsupportedOs, "unsupportedOs", "macOS 14"),
        (Applied::Applied, "proxy", "新连接使用 Sip 的代理"),
    ];
    for (i, (outcome, state, words)) in cases.into_iter().enumerate() {
        *lock(&NEXT) = outcome;
        let resp = save(
            &e.state,
            json!({"subcast": {"proxy": format!("http://127.0.0.1:{}", 7001 + i)}}),
        )
        .unwrap();
        let notice = resp["proxyNotice"].as_str().unwrap();
        assert_eq!(webview_state(&resp), state);
        assert!(notice.contains(words), "{notice}");
        if outcome != Applied::Applied {
            assert!(!notice.contains("新连接使用"), "{notice}");
        }
    }
}

#[test]
fn concurrent_saves_reach_webkit_in_the_order_they_were_written() {
    let e = env();
    let threads: Vec<_> = (0..12)
        .map(|i| {
            let state = e.state.clone();
            std::thread::spawn(move || {
                save(
                    &state,
                    json!({"subcast": {"proxy": format!("http://127.0.0.1:{}", 9000 + i)}}),
                )
                .unwrap();
            })
        })
        .collect();
    for t in threads {
        t.join().unwrap();
    }
    let calls = calls();
    assert!(!calls.is_empty());
    for (route, saved_then) in &calls {
        assert_eq!(
            route, saved_then,
            "each apply sees exactly what its save wrote"
        );
    }
    assert_eq!(
        calls.last().unwrap().0,
        stored(&e.state.subcast).unwrap(),
        "WebKit ends on the saved value"
    );
}
