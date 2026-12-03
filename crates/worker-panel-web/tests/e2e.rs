use serde_json::{Value, json};
use std::{
    fs::{self, File, FileTimes, OpenOptions},
    io::{BufRead, BufReader, Read, Write},
    net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant, SystemTime},
};
use tempfile::TempDir;
use worker_panel_web::{
    appindex::AppSession,
    auth::{Auth, RATE_WINDOW, SESSION_TTL, csrf_valid, session_cookie, token_matches},
    config::{Config, load_token},
    server::{App, BODY_DEADLINE, LOG_CAP, Logger},
    settings::{Settings, valid_session_id},
    store::{Inbox, MAX_BODY, RECENT, Store},
};

static CLI_SERVE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn usage_requires_a_session_and_returns_three_providers() {
    let h = Harness::new();
    assert_status(&h.request("GET", "/api/usage", &[], b""), 401);
    let reply = h.request("GET", "/api/usage", &[("Cookie", &h.login())], b"");
    assert_status(&reply, 200);
    let response = body(&reply);
    assert!(response["generated_at"].is_string());
    let providers = response["providers"].as_array().unwrap();
    assert_eq!(providers.len(), 3);
    for (p, id) in providers.iter().zip(["chatgpt", "claude", "gemini"]) {
        assert_eq!(p["id"], id);
        assert_eq!(p["available"], false);
        assert_eq!(p["windows"], json!([]));
        assert_eq!(p["stale"], false);
        assert!(p["source"].is_null() && p["as_of"].is_null());
    }
}

struct TestServer(std::process::Child);
impl TestServer {
    fn start(profile: &Path) -> Self {
        Self(
            std::process::Command::new(env!("CARGO_BIN_EXE_worker-panel-web"))
                .arg("serve")
                .env("WF_HOME", profile)
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap(),
        )
    }
}
impl Drop for TestServer {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn json_posts_require_named_objects_and_string_enums() {
    let h = Harness::new();
    let cookie = h.login();
    let headers = [
        ("Cookie", cookie.as_str()),
        ("X-WPW", "1"),
        ("Content-Type", "application/json"),
    ];
    let route = "/api/sessions/session-01";
    let good = good();
    for (pointer, wrong_shape) in [
        (
            "",
            json!([
                "general",
                "revision",
                good["main"],
                good["claude"],
                good["gpt"]
            ]),
        ),
        ("/main", json!(["opus", "high", false])),
        ("/claude/0", json!(["sonnet", "medium", "auto"])),
        ("/gpt/0", json!(["high", "xhigh", false, "impl-main"])),
        ("/mode", json!({"general":null})),
        ("/workflow", json!({"revision":null})),
        ("/main/model", json!({"opus":null})),
        ("/main/effort", json!({"high":null})),
        ("/claude/0/trait", json!({"auto":null})),
        ("/gpt/0/model", json!({"high":null})),
    ] {
        let mut value = good.clone();
        *value.pointer_mut(pointer).unwrap() = wrong_shape;
        assert_status(
            &h.request(
                "POST",
                route,
                &headers,
                &serde_json::to_vec(&value).unwrap(),
            ),
            400,
        );
    }
    let duplicate = good.to_string().replace(
        "\"model\":\"opus\"",
        "\"model\":\"haiku\",\"model\":\"opus\"",
    );
    assert_status(
        &h.request("POST", route, &headers, duplicate.as_bytes()),
        400,
    );
    assert!(!h.dir.path().join("inbox/session-01.json").exists());
    for invalid in ["[]", "null", "broken"] {
        assert_status(
            &h.request("POST", "/logout", &headers, invalid.as_bytes()),
            400,
        );
    }
    assert_status(&h.request("GET", route, &headers, b""), 200);
}

#[test]
fn replacing_an_inbox_remains_visible_after_acknowledgement() {
    let h = Harness::new();
    let cookie = h.login();
    let headers = [
        ("Cookie", cookie.as_str()),
        ("X-WPW", "1"),
        ("Content-Type", "application/json"),
    ];
    let route = "/api/sessions/session-01";
    let post = || {
        body(&h.request(
            "POST",
            route,
            &headers,
            &serde_json::to_vec(&good()).unwrap(),
        ))["nonce"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let detail = || body(&h.request("GET", route, &headers, b""));
    let path = h.dir.path().join("state/session-01.json");
    let mut state: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    state["applied_nonce"] = json!("older-ack");
    fs::write(&path, serde_json::to_vec(&state).unwrap()).unwrap();
    assert!(detail()["inbox_nonce"].is_null());
    let first = post();
    let waiting = detail();
    assert_eq!(waiting["applied_nonce"], "older-ack");
    assert_eq!(waiting["inbox_nonce"], first);
    let second = post();
    assert_ne!(first, second);
    let replaced = detail();
    assert_eq!(replaced["inbox_nonce"], second);
    assert_eq!(replaced["pending_nonce"], second);
    state["applied_nonce"] = json!(second);
    fs::write(&path, serde_json::to_vec(&state).unwrap()).unwrap();
    let acknowledged = detail();
    assert!(acknowledged["pending_nonce"].is_null());
    assert_eq!(acknowledged["inbox_nonce"], second);
    assert_eq!(acknowledged["applied_nonce"], second);
}

#[test]
fn session_list_caps_rows_and_serialized_bytes_newest_first() {
    use worker_panel_web::store::{MAX_SESSION_LIST_BYTES, MAX_SESSION_ROWS};
    let h = Harness::new();
    let cookie = h.login();
    let get = || h.request("GET", "/api/sessions", &[("Cookie", &cookie)], b"");
    let root = h.dir.path();
    fs::remove_file(root.join("state/session-01.json")).unwrap();
    for i in 0..=MAX_SESSION_ROWS {
        state(
            root,
            &format!("session-{i:03}"),
            Duration::from_secs(i as u64),
        );
    }
    let rows = body(&get());
    let rows = rows.as_array().unwrap();
    assert_eq!(rows.len(), MAX_SESSION_ROWS);
    for (i, row) in rows.iter().enumerate() {
        assert_eq!(row["session_id"], format!("session-{i:03}"));
    }
    let base = SystemTime::now();
    let label = "한\"".repeat(12_000);
    for i in 0..6 {
        let path = root.join(format!("state/session-{i:03}.json"));
        let mut doc: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        doc["label"] = json!(label);
        fs::write(&path, serde_json::to_vec(&doc).unwrap()).unwrap();
        File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_times(FileTimes::new().set_modified(base - Duration::from_secs(i)))
            .unwrap();
    }
    let response = get();
    assert_status(&response, 200);
    let wire = response.split_once("\r\n\r\n").unwrap().1;
    let rows: Vec<Value> = serde_json::from_str(wire).unwrap();
    assert!(wire.len() <= MAX_SESSION_LIST_BYTES);
    assert!((1..6).contains(&rows.len()));
    assert!(wire.len() + serde_json::to_vec(&rows[0]).unwrap().len() + 1 > MAX_SESSION_LIST_BYTES);
    for (i, row) in rows.iter().enumerate() {
        assert_eq!(row["session_id"], format!("session-{i:03}"));
        assert_eq!(row["label"], label);
    }
}

#[cfg(windows)]
#[test]
fn log_rotation_retries_transient_windows_sharing_conflicts() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("server.log");
    let logger = Logger::new(path.clone());
    logger.event("original event").unwrap();
    File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len(LOG_CAP)
        .unwrap();
    let lock = File::options()
        .read(true)
        .share_mode(3)
        .open(&path)
        .unwrap();
    thread::scope(|scope| {
        scope.spawn(move || {
            thread::sleep(Duration::from_millis(30));
            drop(lock);
        });
        logger.event("after transient lock").unwrap();
    });
    assert_eq!(
        fs::metadata(dir.path().join("server.log.1")).unwrap().len(),
        LOG_CAP
    );
    assert!(
        fs::read_to_string(&path)
            .unwrap()
            .contains("after transient lock")
    );
    assert!(!dir.path().join("server.log.fallback").exists());
    File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len(LOG_CAP)
        .unwrap();
    let _persistent_lock = File::options()
        .read(true)
        .share_mode(3)
        .open(&path)
        .unwrap();
    let start = Instant::now();
    logger.event("after retry budget").unwrap();
    assert!(start.elapsed() < Duration::from_secs(2));
    let fallback = fs::read_to_string(dir.path().join("server.log.fallback")).unwrap();
    assert!(fallback.contains("log rotation failed") && fallback.contains("after retry budget"));
}

fn good() -> Value {
    json!({"mode":"general","workflow":"revision","main":{"model":"opus","effort":"high","fast":false},"claude":[{"model":"sonnet","effort":"medium","trait":"auto"}],"gpt":[{"model":"high","effort":"xhigh","fast":false,"trait":"impl-main"}]})
}
fn parse(value: &Value) -> Result<Settings, String> {
    Settings::parse(&serde_json::to_vec(value).unwrap())
}
fn state(root: &Path, id: &str, age: Duration) {
    fs::create_dir_all(root.join("state")).unwrap();
    let path = root.join("state").join(format!("{id}.json"));
    fs::write(&path, serde_json::to_vec(&json!({"session_id":id,"label":"테스트 폴더","updated_at":"2026-11-17T03:00:00Z","applied_nonce":null,"settings":good()})).unwrap()).unwrap();
    File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_times(FileTimes::new().set_modified(SystemTime::now() - age))
        .unwrap();
}

#[test]
fn valid_settings_all_choices_and_slot_boundaries() {
    assert!(parse(&good()).is_ok());
    for (pointer, values) in [
        (
            "/mode",
            vec![
                "general",
                "arch",
                "research",
                "study",
                "ai-review",
                "aireview",
            ],
        ),
        (
            "/workflow",
            vec!["revision", "crit", "code", "research", "panel", "policy"],
        ),
        ("/main/model", vec!["opus", "sonnet", "haiku"]),
        ("/claude/0/model", vec!["opus", "sonnet", "haiku"]),
        ("/gpt/0/model", vec!["high", "mid", "low"]),
    ] {
        for value in values {
            let mut v = good();
            *v.pointer_mut(pointer).unwrap() = json!(value);
            assert!(parse(&v).is_ok(), "{pointer} {value}");
        }
    }
    for pointer in ["/main/effort", "/claude/0/effort", "/gpt/0/effort"] {
        for effort in ["low", "medium", "high", "xhigh", "max"] {
            let mut v = good();
            *v.pointer_mut(pointer).unwrap() = json!(effort);
            assert!(parse(&v).is_ok());
        }
    }
    for pointer in ["/claude/0/trait", "/gpt/0/trait"] {
        for role in [
            "auto",
            "debate-attack",
            "debate-defense",
            "impl-main",
            "impl-sub",
            "review-main",
            "review-sub",
            "research-main",
            "research-sub",
        ] {
            let mut v = good();
            *v.pointer_mut(pointer).unwrap() = json!(role);
            assert!(parse(&v).is_ok());
        }
    }
    for (kind, max) in [("claude", 6), ("gpt", 8)] {
        for count in [0, max, max + 1] {
            let mut v = good();
            v[kind] = json!(vec![v[kind][0].clone(); count]);
            assert_eq!(parse(&v).is_ok(), count <= max, "{kind} count={count}");
        }
    }
}

#[test]
fn reject_each_bad_field_and_type() {
    for pointer in [
        "/mode",
        "/workflow",
        "/main/model",
        "/main/effort",
        "/claude/0/model",
        "/claude/0/effort",
        "/claude/0/trait",
        "/gpt/0/model",
        "/gpt/0/effort",
        "/gpt/0/trait",
    ] {
        for bad in [json!("invalid"), json!(123), Value::Null] {
            let mut v = good();
            *v.pointer_mut(pointer).unwrap() = bad;
            assert!(parse(&v).is_err(), "{pointer}");
        }
    }
    for pointer in ["/main/fast", "/gpt/0/fast"] {
        for bad in [json!("false"), json!(0), Value::Null] {
            let mut v = good();
            *v.pointer_mut(pointer).unwrap() = bad;
            assert!(parse(&v).is_err(), "{pointer}");
        }
    }
    for pointer in ["/main", "/claude", "/gpt"] {
        let mut v = good();
        *v.pointer_mut(pointer).unwrap() = json!("bad");
        assert!(parse(&v).is_err());
    }
    assert!(Settings::parse(b"not json").is_err());
    assert!(Settings::parse(b"[]").is_err());
    assert!(Settings::parse(&[0xff, 0xfe]).is_err());
    let duplicate =
        serde_json::to_string(&good())
            .unwrap()
            .replacen("{", "{\"mode\":\"general\",", 1);
    assert!(Settings::parse(duplicate.as_bytes()).is_err());
}

#[test]
fn reject_unknown_and_missing_fields_at_every_level() {
    for pointer in ["", "/main", "/claude/0", "/gpt/0"] {
        let mut v = good();
        v.pointer_mut(pointer)
            .unwrap()
            .as_object_mut()
            .unwrap()
            .insert("unexpected".into(), json!(1));
        assert!(parse(&v).is_err(), "unknown {pointer}");
        let keys: Vec<_> = good()
            .pointer(pointer)
            .unwrap()
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        for key in keys {
            let mut v = good();
            v.pointer_mut(pointer)
                .unwrap()
                .as_object_mut()
                .unwrap()
                .remove(&key);
            assert!(parse(&v).is_err(), "missing {pointer}/{key}");
        }
    }
}

#[test]
fn session_id_pattern() {
    for id in ["abcd-123", &"a".repeat(64), "ABCDEFGH", "12345678"] {
        assert!(valid_session_id(id));
    }
    for id in [
        "",
        "short",
        "../abcde",
        "abcdefgh/",
        "abcd_123",
        "한글세션아이디",
        "abcdefgh.json",
        "%2e%2e%2f",
        &"a".repeat(65),
    ] {
        assert!(!valid_session_id(id), "{id}");
    }
}

#[test]
fn token_generation_persistence_and_constant_time_comparison() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("auth/token");
    let loaded = load_token(&path).unwrap();
    assert!(!loaded.regenerated);
    let token = loaded.value;
    assert_eq!(token.len(), 64);
    assert!(token.bytes().all(|b| b.is_ascii_hexdigit()));
    assert_eq!(load_token(&path).unwrap().value, token);
    assert!(token_matches(&token, &token));
    assert!(!token_matches(&token, ""));
    assert!(!token_matches(&token, &"x".repeat(64)));
    for index in 0..64 {
        let mut changed = token.as_bytes().to_vec();
        changed[index] = if changed[index] == b'0' { b'1' } else { b'0' };
        assert!(!token_matches(
            &token,
            std::str::from_utf8(&changed).unwrap()
        ));
    }
    let mut previous = token;
    for corrupt in [
        b"invalid existing token".to_vec(),
        vec![],
        vec![0xff, 0xfe],
        vec![b'x'; 1025],
    ] {
        // An editor can replace a token file on save. Install the corrupt
        // fixture at the same path without changing the generated file's ACL.
        let edit = path.with_extension("edit");
        fs::write(&edit, corrupt).unwrap();
        fs::rename(edit, &path).unwrap();
        let replacement = load_token(&path).unwrap();
        assert!(replacement.regenerated);
        assert_eq!(replacement.value.len(), 64);
        assert!(replacement.value != previous);
        assert!(fs::read_to_string(&path).unwrap() == replacement.value);
        assert!(!load_token(&path).unwrap().regenerated);
        previous = replacement.value;
    }
}

#[test]
fn padded_token_is_read_without_rewriting_the_file() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("token");
    let token = "AbCd0123".repeat(8);
    for text in [
        format!("\u{feff}{token}\r\n"),
        format!("\t \u{feff} \n{token}\u{2003}"),
        format!(
            "{}\u{feff}{token}{}",
            " ".repeat(1023),
            "\u{2003}".repeat(512)
        ),
    ] {
        fs::write(&path, &text).unwrap();
        let loaded = load_token(&path).unwrap();
        assert!(!loaded.regenerated);
        assert_eq!(loaded.value, token);
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
    }
}

#[cfg(windows)]
#[test]
fn token_ticket_and_lock_have_protected_owner_only_acls() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("token");
    fs::write(&path, "0123 4567").unwrap();
    assert!(load_token(&path).unwrap().regenerated);
    worker_panel_web::ticket::issue(dir.path()).unwrap();
    for path in [
        path,
        dir.path().join("state/panel/open-ticket"),
        dir.path().join("state/panel/open-ticket.lock"),
    ] {
        let result = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command",
            "$ErrorActionPreference='Stop'; $a=Get-Acl -LiteralPath $env:WPW_TEST_TOKEN; $sid=[System.Security.Principal.WindowsIdentity]::GetCurrent().User; $r=@($a.GetAccessRules($true,$true,[System.Security.Principal.SecurityIdentifier])); if (!$a.AreAccessRulesProtected -or $a.GetOwner($sid.GetType()) -ne $sid -or $r.Count -ne 1 -or $r[0].IdentityReference -ne $sid -or $r[0].AccessControlType -ne 'Allow') { $d=($r | ForEach-Object { '{0}:{1}:{2}:{3}' -f $_.IdentityReference,$_.AccessControlType,$_.FileSystemRights,$_.IsInherited }) -join ';'; Write-Output ('protected={0} owner={1} me={2} rules={3}' -f $a.AreAccessRulesProtected,$a.GetOwner($sid.GetType()),$sid,$d); exit 1 }"])
        .env("WPW_TEST_TOKEN", &path)
        // A PowerShell 7 parent (the CI shell) breaks 5.1's module loading.
        .env_remove("PSModulePath")
        .output().unwrap();
        assert!(
            result.status.success(),
            "owner-only ACL check failed for {}: {} {}",
            path.display(),
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
    }
}

#[test]
fn rate_limit_per_ip_and_exact_window() {
    let mut auth = Auth::default();
    let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let other = "127.0.0.2".parse().unwrap();
    let now = Instant::now();
    for _ in 0..5 {
        assert!(!auth.limited(ip, now));
        auth.failed(ip, now);
    }
    assert!(auth.limited(ip, now));
    assert!(!auth.limited(other, now));
    assert!(auth.limited(ip, now + RATE_WINDOW - Duration::from_nanos(1)));
    assert!(!auth.limited(ip, now + RATE_WINDOW));
}

#[test]
fn cookies_sessions_expire_at_thirty_days() {
    let mut auth = Auth::default();
    let now = Instant::now();
    let id = auth.issue(now).unwrap();
    let cookie = session_cookie(&id);
    assert!(cookie.contains("HttpOnly"));
    assert!(cookie.contains("SameSite=Strict"));
    assert!(cookie.contains("Path=/"));
    assert!(!cookie.contains("Secure"));
    assert!(auth.valid(Some(&format!("other=value; wpw_session={id}")), now));
    assert!(!auth.valid(None, now));
    assert!(!auth.valid(Some("wpw_session=unknown"), now));
    assert!(!auth.valid(Some(&format!("wpw_session={id}; wpw_session={id}")), now));
    assert!(auth.valid(Some(&cookie), now + SESSION_TTL - Duration::from_nanos(1)));
    assert!(!auth.valid(Some(&cookie), now + SESSION_TTL));
    let mut restarted = Auth::default();
    assert!(!restarted.valid(Some(&cookie), now));
}

#[test]
fn csrf_needs_exact_header_and_json() {
    assert!(csrf_valid(Some("1"), Some("application/json")));
    assert!(csrf_valid(
        Some("1"),
        Some("application/json; charset=utf-8")
    ));
    for (guard, mime) in [
        (None, Some("application/json")),
        (Some("true"), Some("application/json")),
        (Some("1"), None),
        (Some("1"), Some("text/plain")),
        (Some("1"), Some("application/jsonx")),
    ] {
        assert!(!csrf_valid(guard, mime));
    }
}

#[test]
fn config_defaults_persist_and_bind_refuses_wildcards() {
    let dir = TempDir::new().unwrap();
    let mut config = Config::load(dir.path()).unwrap();
    assert_eq!(config.bind, "127.0.0.1:8765");
    assert_eq!(config.state_dir, dir.path().join("state/panel/remote"));
    assert!(dir.path().join("state/panel/config.json").exists());
    assert!(!config.token_file.exists());
    for bind in [
        "0.0.0.0:8765",
        "[::]:8765",
        "[::ffff:0.0.0.0]:8765",
        "localhost:8765",
        "192.168.1.5:8765",
        "100.1.2.3:8765",
        "127.0.0.1:99999",
    ] {
        config.bind = bind.into();
        assert!(config.address().is_err(), "{bind}");
    }
    for bind in [
        "127.0.0.1:0",
        "[::1]:8765",
        "100.64.0.1:8765",
        "100.127.255.254:8765",
        "[fd7a:115c:a1e0::1]:8765",
    ] {
        config.bind = bind.into();
        assert!(config.address().is_ok(), "{bind}");
    }
    config.bind = "127.0.0.1:9876".into();
    let path = dir.path().join("state/panel/config.json");
    fs::write(&path, serde_json::to_vec(&config).unwrap()).unwrap();
    assert_eq!(Config::load(dir.path()).unwrap().bind, "127.0.0.1:9876");
    let mut bad = serde_json::to_value(config).unwrap();
    bad["state_dir"] = json!("elsewhere");
    fs::write(path, serde_json::to_vec(&bad).unwrap()).unwrap();
    assert!(Config::load(dir.path()).is_err());
}

#[test]
fn extra_hosts_config_is_optional_and_rejects_non_authorities() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("state/panel/config.json");
    let mut config = serde_json::to_value(Config::load(dir.path()).unwrap()).unwrap();
    config.as_object_mut().unwrap().remove("extra_hosts");
    fs::write(&path, serde_json::to_vec(&config).unwrap()).unwrap();
    assert!(Config::load(dir.path()).unwrap().extra_hosts.is_empty());
    config["extra_hosts"] = json!(["127.0.0.1:80", "pc.example.ts.net:8765", "[::1]:80"]);
    fs::write(&path, serde_json::to_vec(&config).unwrap()).unwrap();
    assert_eq!(Config::load(dir.path()).unwrap().extra_hosts.len(), 3);
    for bad in [
        "",
        "*.example",
        "http://pc",
        "pc/path",
        "pc:",
        "pc:99999",
        "pc:abc",
        "user@pc",
        "pc,other",
    ] {
        config["extra_hosts"] = json!([bad]);
        fs::write(&path, serde_json::to_vec(&config).unwrap()).unwrap();
        assert!(Config::load(dir.path()).is_err(), "{bad}");
    }
}

#[test]
fn extra_hosts_require_ip_or_tailnet_name_and_explicit_port() {
    let dir = TempDir::new().unwrap();
    let mut config = Config::load(dir.path()).unwrap();
    let path = dir.path().join("state/panel/config.json");
    for host in [
        "localhost:80",
        "pc:8765",
        "pc.example:8765",
        "ts.net:80",
        "pc.ts.net.example:80",
        "127.0.0.1",
        "[::1]",
        "::1:80",
        "pc.tail.ts.net",
        "pc.ts.net.:80",
        "user@pc.ts.net:80",
        "-bad.ts.net:80",
        "256.1.2.3:80",
    ] {
        config.extra_hosts = vec![host.into()];
        fs::write(&path, serde_json::to_vec(&config).unwrap()).unwrap();
        assert!(Config::load(dir.path()).is_err(), "{host}");
    }
    config.extra_hosts = vec![
        "PC.TAIL.TS.NET:8765".into(),
        "[fd7a:115c:a1e0::1]:8765".into(),
        "100.64.0.1:8765".into(),
    ];
    fs::write(&path, serde_json::to_vec(&config).unwrap()).unwrap();
    assert_eq!(
        Config::load(dir.path()).unwrap().extra_hosts,
        config.extra_hosts
    );
}

#[test]
fn atomic_inbox_replaces_complete_json_and_rejects_unknown_sessions() {
    let dir = TempDir::new().unwrap();
    state(dir.path(), "session-01", Duration::ZERO);
    let store = Store::new(dir.path().into());
    let original = fs::read(dir.path().join("state/session-01.json")).unwrap();
    let nonce = store.write("session-01", parse(&good()).unwrap()).unwrap();
    assert_eq!(nonce.len(), 32);
    let file = dir.path().join("inbox/session-01.json");
    let inbox: Inbox = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    assert_eq!(inbox.nonce, nonce);
    assert!(inbox.requested_at.ends_with('Z'));
    assert_eq!(inbox.settings, parse(&good()).unwrap());
    let mut changed = good();
    changed["main"]["fast"] = json!(true);
    let new_nonce = store.write("session-01", parse(&changed).unwrap()).unwrap();
    assert_ne!(new_nonce, nonce);
    let inbox: Inbox = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
    assert_eq!(inbox.nonce, new_nonce);
    assert!(inbox.settings.main.fast);
    assert_eq!(fs::read_dir(dir.path().join("inbox")).unwrap().count(), 1);
    assert_eq!(
        fs::read(dir.path().join("state/session-01.json")).unwrap(),
        original
    );
    assert!(store.write("unknown-01", parse(&good()).unwrap()).is_err());
    assert!(
        store
            .write("../session-01", parse(&good()).unwrap())
            .is_err()
    );
}

#[test]
fn atomic_write_never_exposes_partial_json_to_readers() {
    let dir = TempDir::new().unwrap();
    state(dir.path(), "session-01", Duration::ZERO);
    let store = Store::new(dir.path().into());
    store.write("session-01", parse(&good()).unwrap()).unwrap();
    let path = dir.path().join("inbox/session-01.json");
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    let reader = thread::spawn(move || {
        let mut reads = 0;
        while !flag.load(Ordering::Relaxed) {
            match fs::read(&path) {
                Ok(bytes) => {
                    let _: Inbox = serde_json::from_slice(&bytes)
                        .expect("reader must only see complete inbox JSON");
                    reads += 1;
                }
                Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {}
                Err(e) => panic!("inbox disappeared: {e}"),
            }
            thread::yield_now();
        }
        reads
    });
    for _ in 0..20 {
        store.write("session-01", parse(&good()).unwrap()).unwrap();
    }
    stop.store(true, Ordering::Relaxed);
    assert!(reader.join().unwrap() > 0);
}

#[test]
fn session_filter_uses_mtime_newest_first_and_pending_nonce() {
    let dir = TempDir::new().unwrap();
    let store = Store::new(dir.path().into());
    assert!(store.list(SystemTime::now()).unwrap().is_empty());
    state(dir.path(), "old-0001", RECENT + Duration::from_secs(1));
    state(dir.path(), "recent-1", Duration::from_secs(60));
    state(dir.path(), "recent-2", Duration::ZERO);
    fs::write(dir.path().join("state/corrupt-1.json"), b"{").unwrap();
    let nonce = store.write("recent-2", parse(&good()).unwrap()).unwrap();
    let mut skipped = Vec::new();
    let rows = store
        .list_with_skips(SystemTime::now(), |name| skipped.push(name.to_owned()))
        .unwrap();
    assert_eq!(skipped, ["corrupt-1.json"]);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].session_id, "recent-2");
    assert_eq!(rows[1].session_id, "recent-1");
    assert_eq!(rows[0].pending_nonce.as_deref(), Some(nonce.as_str()));
    assert!(rows[1].pending_nonce.is_none());
    let path = dir.path().join("state/recent-2.json");
    let mut value: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    value["applied_nonce"] = json!(nonce);
    fs::write(path, serde_json::to_vec(&value).unwrap()).unwrap();
    assert!(store.detail("recent-2").unwrap().pending_nonce.is_none());
    assert!(store.detail("old-0001").is_ok());
}

#[cfg(windows)]
#[test]
fn inbox_retries_windows_sharing_errors_and_preserves_old_file_on_failure() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = TempDir::new().unwrap();
    state(dir.path(), "session-01", Duration::ZERO);
    let store = Store::new(dir.path().into());
    store.write("session-01", parse(&good()).unwrap()).unwrap();
    let path = dir.path().join("inbox/session-01.json");
    // Allow readers/writers, but deny delete/rename while this handle is held.
    let locked = OpenOptions::new()
        .read(true)
        .share_mode(3)
        .open(&path)
        .unwrap();
    let release = thread::spawn(move || {
        thread::sleep(Duration::from_millis(100));
        drop(locked);
    });
    store.write("session-01", parse(&good()).unwrap()).unwrap();
    release.join().unwrap();
    let original = fs::read(&path).unwrap();
    let locked = OpenOptions::new()
        .read(true)
        .share_mode(3)
        .open(&path)
        .unwrap();
    assert!(store.write("session-01", parse(&good()).unwrap()).is_err());
    assert_eq!(fs::read(&path).unwrap(), original);
    assert_eq!(fs::read_dir(dir.path().join("inbox")).unwrap().count(), 1);
    drop(locked);
}

#[cfg(windows)]
#[test]
fn another_session_can_write_during_rename_backoff() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = TempDir::new().unwrap();
    for id in ["session-01", "session-02"] {
        state(dir.path(), id, Duration::ZERO);
    }
    let store = Store::new(dir.path().into());
    store.write("session-01", parse(&good()).unwrap()).unwrap();
    let inbox = dir.path().join("inbox");
    let locked = OpenOptions::new()
        .read(true)
        .share_mode(3)
        .open(inbox.join("session-01.json"))
        .unwrap();
    thread::scope(|scope| {
        let busy = scope.spawn(|| store.write("session-01", parse(&good()).unwrap()));
        let deadline = Instant::now() + Duration::from_secs(2);
        while fs::read_dir(&inbox).unwrap().count() == 1 {
            assert!(
                Instant::now() < deadline,
                "writer did not create its temporary file"
            );
            thread::yield_now();
        }
        store.write("session-02", parse(&good()).unwrap()).unwrap();
        assert!(!busy.is_finished());
        drop(locked);
        busy.join().unwrap().unwrap();
    });
}

#[test]
fn state_filename_must_match() {
    let dir = TempDir::new().unwrap();
    state(dir.path(), "session-01", Duration::ZERO);
    let store = Store::new(dir.path().into());
    fs::rename(
        dir.path().join("state/session-01.json"),
        dir.path().join("state/session-02.json"),
    )
    .unwrap();
    assert!(store.detail("session-02").is_err());
}

#[test]
fn state_and_inbox_have_independent_read_limits() {
    let dir = TempDir::new().unwrap();
    let id = "session-01";
    state(dir.path(), id, Duration::ZERO);
    let store = Store::new(dir.path().into());
    store.write(id, parse(&good()).unwrap()).unwrap();
    for (directory, limit) in [("state", 256 * 1024), ("inbox", 64 * 1024)] {
        let path = dir.path().join(directory).join("session-01.json");
        let mut bytes = fs::read(&path).unwrap();
        bytes.resize(limit, b' ');
        fs::write(&path, &bytes).unwrap();
        assert!(store.detail(id).is_ok(), "{directory} at limit");
        bytes.push(b' ');
        fs::write(&path, &bytes).unwrap();
        assert!(store.detail(id).is_err(), "{directory} over limit");
        fs::write(&path, &bytes[..limit]).unwrap();
    }
}

#[test]
fn log_is_size_capped() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("logs/server.log");
    let logger = Logger::new(path.clone());
    logger.event("startup bind=127.0.0.1:0").unwrap();
    OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len(LOG_CAP)
        .unwrap();
    logger.event("login fail ip=127.0.0.1").unwrap();
    assert!(fs::metadata(&path).unwrap().len() < LOG_CAP);
    assert!(fs::read_to_string(path).unwrap().contains("login fail"));
    let archive = dir.path().join("logs/server.log.1");
    assert_eq!(fs::metadata(&archive).unwrap().len(), LOG_CAP);
    assert!(
        fs::read_to_string(&archive)
            .unwrap()
            .contains("startup bind=127.0.0.1:0")
    );
    OpenOptions::new()
        .write(true)
        .open(dir.path().join("logs/server.log"))
        .unwrap()
        .set_len(LOG_CAP)
        .unwrap();
    logger.event("second rotation").unwrap();
    let rotated = fs::read_to_string(archive).unwrap();
    assert!(rotated.contains("login fail"));
    assert!(!rotated.contains("startup bind"));
}

struct Harness {
    dir: TempDir,
    addr: SocketAddr,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<thread::JoinHandle<()>>,
    token: String,
}
impl Harness {
    fn new() -> Self {
        Self::with_hosts(Vec::new())
    }
    fn with_hosts(extra_hosts: Vec<String>) -> Self {
        let dir = TempDir::new().unwrap();
        state(dir.path(), "session-01", Duration::ZERO);
        state(dir.path(), "old-0001", RECENT + Duration::from_secs(1));
        let config = Config {
            bind: "127.0.0.1:0".into(),
            state_dir: dir.path().into(),
            token_file: dir.path().join("token"),
            extra_hosts,
            home: dir.path().into(),
        };
        let token = load_token(&config.token_file).unwrap().value;
        let listener = TcpListener::bind(config.address().unwrap()).unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        let roots = worker_panel_web::usage::UsageRoots {
            t3: Some(dir.path().join("t3")),
            codex: Some(dir.path().join("codex")),
            claude: Some(dir.path().join("claude")),
        };
        let app =
            App::with_usage_roots(&config, token.clone(), dir.path().join("server.log"), roots);
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let thread = thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .max_blocking_threads(32)
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async move {
                let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                app.serve_until(listener, async {
                    let _ = stopped.await;
                })
                .await
                .unwrap();
            });
        });
        Self {
            dir,
            addr,
            stop: Some(stop),
            thread: Some(thread),
            token,
        }
    }
    fn request(&self, method: &str, path: &str, headers: &[(&str, &str)], body: &[u8]) -> String {
        let mut stream = TcpStream::connect(self.addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        write!(
            stream,
            "{method} {path} HTTP/1.1\r\nConnection: close\r\nContent-Length: {}\r\n",
            body.len()
        )
        .unwrap();
        if !headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("host"))
        {
            write!(stream, "Host: {}\r\n", self.addr).unwrap();
        }
        for (name, value) in headers {
            write!(stream, "{name}: {value}\r\n").unwrap();
        }
        stream.write_all(b"\r\n").unwrap();
        stream.write_all(body).unwrap();
        stream.flush().unwrap();
        let mut reader = BufReader::new(stream);
        let mut reply = String::new();
        loop {
            let start = reply.len();
            assert_ne!(
                reader.read_line(&mut reply).unwrap(),
                0,
                "incomplete HTTP head"
            );
            if &reply[start..] == "\r\n" {
                break;
            }
        }
        // A fixed-length response is complete at Content-Length. Windows
        // may reset the socket afterward when the server rejected an upload.
        let length = reply.lines().find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse::<usize>().unwrap())
        });
        if let Some(n) = length {
            let mut body = vec![0; n];
            reader.read_exact(&mut body).unwrap();
            reply.push_str(std::str::from_utf8(&body).unwrap());
        } else {
            reader.read_to_string(&mut reply).unwrap();
        }
        reply
    }
    fn login(&self) -> String {
        let reply = self.request(
            "POST",
            "/login",
            &[("Content-Type", "application/x-www-form-urlencoded")],
            format!("token={}", self.token).as_bytes(),
        );
        assert_status(&reply, 303);
        assert!(
            reply
                .lines()
                .any(|line| line.starts_with("set-cookie: ") && line.ends_with("Max-Age=2592000"))
        );
        reply
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("set-cookie")
                    .then(|| value.trim().split(';').next().unwrap().to_owned())
            })
            .unwrap()
    }
}
impl Drop for Harness {
    fn drop(&mut self) {
        let _ = self.stop.take().unwrap().send(());
        self.thread.take().unwrap().join().unwrap();
    }
}
fn assert_status(reply: &str, status: u16) {
    assert!(
        reply.starts_with(&format!("HTTP/1.1 {status} ")),
        "expected {status}: {}",
        reply.lines().next().unwrap_or("")
    );
}
fn body(reply: &str) -> Value {
    serde_json::from_str(reply.split_once("\r\n\r\n").unwrap().1).unwrap()
}

fn run_open_cli(home: &Path, addr: SocketAddr) -> std::process::Output {
    open_with_target(home, addr, &[], "")
}

fn open_with_target(
    home: &Path,
    addr: SocketAddr,
    extra: &[&str],
    thread: &str,
) -> std::process::Output {
    let panel = home.join("state/panel");
    fs::create_dir_all(&panel).unwrap();
    fs::write(
        panel.join("config.json"),
        json!({"bind": addr.to_string()}).to_string(),
    )
    .unwrap();
    std::process::Command::new(env!("CARGO_BIN_EXE_worker-panel-web"))
        .args(["open", "--no-browser", "--print-url"])
        .args(extra)
        .env("T3CODE_THREAD_ID", thread)
        .env("WF_HOME", home)
        .output()
        .unwrap()
}

fn open_cli(h: &Harness) -> String {
    let output = run_open_cli(h.dir.path(), h.addr);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("60 seconds") && stdout.contains("once"));
    stdout
        .lines()
        .next()
        .unwrap()
        .strip_prefix(&format!("http://{}", h.addr))
        .unwrap()
        .to_owned()
}

#[test]
fn open_thread_validates_session_before_redeeming_and_saves_thread_settings() {
    let h = Harness::new();
    let home = h.dir.path();
    assert!(
        !open_with_target(home, h.addr, &["--t3-thread"], " ")
            .status
            .success()
    );
    assert!(
        !open_with_target(home, h.addr, &["--session", "../invalid"], "")
            .status
            .success()
    );
    let id = "t3-ba7816bf8f01cfea414140de5dae2223";
    let output = open_with_target(home, h.addr, &["--t3-thread"], "abc");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    let url = stdout.lines().next().unwrap();
    let ticket = url
        .strip_prefix(&format!("http://{}/open?ticket=", h.addr))
        .unwrap()
        .strip_suffix(&format!("&session={id}"))
        .unwrap();
    for invalid in [
        "",
        "short",
        "%2Fescape",
        "%zz",
        "valid-123&session=other-123",
    ] {
        assert_status(
            &h.request(
                "GET",
                &format!("/open?ticket={ticket}&session={invalid}"),
                &[],
                b"",
            ),
            400,
        );
    }
    let reply = h.request(
        "GET",
        &format!("/open?session=%743-{}&ticket={ticket}", &id[3..]),
        &[],
        b"",
    );
    assert_status(&reply, 303);
    assert!(
        reply
            .lines()
            .any(|line| line == format!("location: /#session={id}"))
    );
    let cookie = reply
        .lines()
        .find_map(|line| line.strip_prefix("set-cookie: "))
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    let headers = [("Cookie", cookie)];
    let sessions = home.join("state/bridge/sessions");
    fs::create_dir_all(&sessions).unwrap();
    let original = br#"{"mode":"arch","workflow":"crit","gpt_slots":[],"extra":"preserved"}"#;
    fs::write(sessions.join("default.json"), original).unwrap();
    let route = format!("/api/codex-sessions/{id}");
    let get = h.request("GET", &route, &headers, b"");
    assert_status(&get, 200);
    assert_eq!(body(&get)["workflow"], "revision");
    let file = sessions.join(format!("{id}.json"));
    assert!(!file.exists());
    assert_status(
        &h.request(
            "POST",
            &route,
            &post_headers(cookie),
            br#"{"mode":"study","study":{"workflow":"quiz"},"gpt_slots":[]}"#,
        ),
        200,
    );
    let saved: Value = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
    assert_eq!(saved["extra"], "preserved");
    assert_eq!(saved["mode"], "general");
    assert_eq!(saved["workflow"], "revision");
    assert!(saved.get("study").is_none());
    assert_eq!(fs::read(sessions.join("default.json")).unwrap(), original);
    let rows = body(&h.request("GET", "/api/sessions", &headers, b""));
    let row = rows
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["session_id"] == id)
        .unwrap();
    assert_eq!(row["codex"], true);
    assert_eq!(row["label"], "T3 thread ba7816bf");
    let explicit = open_with_target(home, h.addr, &["--session", "session-01"], "abc");
    assert!(explicit.status.success());
    assert!(
        String::from_utf8(explicit.stdout)
            .unwrap()
            .lines()
            .next()
            .unwrap()
            .ends_with("&session=session-01")
    );
}

#[test]
fn open_cli_checks_login_headers_before_issuing_a_ticket() {
    let home = TempDir::new().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let unrelated = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut reader = BufReader::new(&stream);
        let mut request = String::new();
        while !request.ends_with("\r\n\r\n") {
            assert_ne!(reader.read_line(&mut request).unwrap(), 0);
        }
        assert!(request.starts_with("GET /login HTTP/1.1\r\n"));
        assert!(!request.contains("ticket"));
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nX-Worker-Panel: 1\r\n")
            .unwrap();
    });
    let output = run_open_cli(home.path(), addr);
    unrelated.join().unwrap();
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("another process may be using the port")
    );
    assert!(output.stdout.is_empty());
    assert!(!home.path().join("state/panel/open-ticket").exists());
}

#[test]
fn open_cli_ticket_redeems_once_under_concurrent_requests() {
    let h = Harness::new();
    let route = open_cli(&h);
    let (success, reused) = thread::scope(|scope| {
        let first = scope.spawn(|| h.request("GET", &route, &[], b""));
        let second = h.request("GET", &route, &[], b"");
        let first = first.join().unwrap();
        if first.starts_with("HTTP/1.1 303 ") {
            (first, second)
        } else {
            (second, first)
        }
    });
    assert_status(&success, 303);
    let mut cookie = None;
    for line in success.lines() {
        if let Some(("set-cookie", value)) = line.split_once(": ") {
            assert!(value.contains("HttpOnly") && value.contains("SameSite=Strict"));
            assert!(value.ends_with("Max-Age=43200"));
            cookie = value.split(';').next();
        }
    }
    assert!(success.lines().any(|s| s == "location: /"));
    assert!(success.lines().any(|s| s == "cache-control: no-store"));
    assert_eq!(
        success
            .lines()
            .filter(|s| s.starts_with("referrer-policy:"))
            .collect::<Vec<_>>(),
        ["referrer-policy: no-referrer"]
    );
    assert!(!h.dir.path().join("state/panel/open-ticket").exists());
    assert_status(
        &h.request("GET", "/api/sessions", &[("Cookie", cookie.unwrap())], b""),
        200,
    );
    assert_status(&reused, 401);
    assert!(!reused.contains("set-cookie:"));
    assert!(
        !fs::read_to_string(h.dir.path().join("server.log"))
            .unwrap()
            .contains(route.strip_prefix("/open?ticket=").unwrap())
    );
}

#[test]
fn invalid_open_requests_do_not_lock_either_login_path() {
    let h = Harness::new();
    let superseded = open_cli(&h);
    let value = superseded.strip_prefix("/open?ticket=").unwrap();
    let valid = open_cli(&h);
    let denied = h.request("GET", &superseded, &[], b"");
    assert_status(&denied, 401);
    for route in [
        "/open",
        "/open?ticket=xyz",
        &format!("{valid}&ticket={value}"),
    ] {
        let reply = h.request("GET", route, &[], b"");
        assert_status(&reply, 401);
        assert_eq!(body(&reply), body(&denied));
        assert!(reply.contains("referrer-policy: no-referrer"));
        assert!(!reply.contains("set-cookie:"));
    }
    for _ in 0..6 {
        assert_status(&h.request("GET", &superseded, &[], b""), 401);
    }
    h.login();
    assert_status(&h.request("GET", &valid, &[], b""), 303);
}

#[test]
fn open_requires_direct_navigation_and_bypasses_password_lockout() {
    let h = Harness::new();
    let route = open_cli(&h);
    for site in [
        "cross-site",
        "cross-site",
        "cross-site",
        "same-site",
        "same-origin",
        "",
    ] {
        let reply = h.request("GET", &route, &[("Sec-Fetch-Site", site)], b"");
        assert_status(&reply, 403);
        assert!(!reply.contains("set-cookie:"));
    }
    for _ in 0..5 {
        assert_status(
            &h.request(
                "POST",
                "/login",
                &[("Content-Type", "application/x-www-form-urlencoded")],
                b"token=incorrect",
            ),
            401,
        );
    }
    assert_status(&h.request("POST", "/login", &[], b""), 429);
    assert_status(
        &h.request("GET", &route, &[("Sec-Fetch-Site", "none")], b""),
        303,
    );
    assert_status(&h.request("GET", &open_cli(&h), &[], b""), 303);
}

#[test]
fn busy_ticket_returns_retry_after_and_preserves_both_login_paths() {
    let h = Harness::new();
    let route = open_cli(&h);
    let lock = File::open(h.dir.path().join("state/panel/open-ticket.lock")).unwrap();
    lock.try_lock().unwrap();
    for _ in 0..5 {
        let reply = h.request("GET", &route, &[], b"");
        assert_status(&reply, 503);
        assert!(reply.lines().any(|line| line == "retry-after: 1"));
        assert!(!reply.contains("set-cookie:"));
    }
    h.login();
    drop(lock);
    assert_status(&h.request("GET", &route, &[], b""), 303);
}

#[cfg(windows)]
#[test]
fn open_refuses_if_deletion_fails() {
    use std::os::windows::fs::OpenOptionsExt;
    let h = Harness::new();
    let route = open_cli(&h);
    let lock = File::options()
        .read(true)
        .share_mode(1)
        .open(h.dir.path().join("state/panel/open-ticket"))
        .unwrap();
    let reply = h.request("GET", &route, &[], b"");
    assert_status(&reply, 401);
    assert!(!reply.contains("set-cookie:"));
    let log = fs::read_to_string(h.dir.path().join("server.log")).unwrap();
    assert!(log.contains("ticket consume error") && log.contains("os error"));
    assert!(!log.contains(route.strip_prefix("/open?ticket=").unwrap()));
    drop(lock);
    assert_status(&h.request("GET", &route, &[], b""), 303);
}

fn post_headers(cookie: &str) -> [(&str, &str); 3] {
    [
        ("Cookie", cookie),
        ("X-WPW", "1"),
        ("Content-Type", "application/json"),
    ]
}

#[test]
fn http_login_csrf_write_poll_and_secret_free_logs() {
    let h = Harness::new();
    assert_status(&h.request("GET", "/", &[], b""), 303);
    assert_status(&h.request("GET", "/api/sessions", &[], b""), 401);
    assert_status(&h.request("GET", "/unknown", &[], b""), 303);
    let login = h.request("GET", "/login", &[], b"");
    assert_status(&login, 200);
    assert!(login.contains("type=\"password\""));
    // no-referrer makes browsers send `Origin: null` on the form POST, which is rejected.
    let policy = login
        .lines()
        .find(|l| l.to_ascii_lowercase().starts_with("referrer-policy:"))
        .unwrap()
        .to_ascii_lowercase();
    assert_eq!(policy.trim(), "referrer-policy: same-origin");
    let cookie = h.login();
    let get = [("Cookie", cookie.as_str())];
    let page = h.request("GET", "/", &get, b"");
    assert_status(&page, 200);
    assert!(page.contains("공통 프리셋"));
    assert!(page.contains("frame-ancestors 'none'"));
    let rows = body(&h.request("GET", "/api/sessions", &get, b""));
    assert_eq!(rows.as_array().unwrap().len(), 1);
    assert_eq!(rows[0]["session_id"], "session-01");
    assert!(rows[0]["pending_nonce"].is_null());
    let payload = serde_json::to_vec(&good()).unwrap();
    assert_status(
        &h.request("POST", "/api/sessions/session-01", &get, &payload),
        403,
    );
    assert_status(
        &h.request(
            "POST",
            "/api/sessions/session-01",
            &[("Cookie", &cookie), ("Content-Type", "application/json")],
            &payload,
        ),
        403,
    );
    assert_status(
        &h.request(
            "POST",
            "/api/sessions/session-01",
            &[
                ("Cookie", &cookie),
                ("X-WPW", "1"),
                ("Content-Type", "text/plain"),
            ],
            &payload,
        ),
        403,
    );
    let post = [
        ("Cookie", cookie.as_str()),
        ("X-WPW", "1"),
        ("Content-Type", "application/json; charset=utf-8"),
    ];
    assert_status(
        &h.request("POST", "/api/sessions/session-01", &post, b"{}"),
        400,
    );
    assert_status(
        &h.request("POST", "/api/sessions/unknown-01", &post, &payload),
        404,
    );
    assert_status(
        &h.request("POST", "/api/sessions/../escape", &post, &payload),
        400,
    );
    let reply = h.request("POST", "/api/sessions/session-01", &post, &payload);
    assert_status(&reply, 200);
    let nonce = body(&reply)["nonce"].as_str().unwrap().to_owned();
    let detail = body(&h.request("GET", "/api/sessions/session-01", &get, b""));
    assert_eq!(detail["pending_nonce"], nonce);
    assert_eq!(detail["settings"], good());
    let rows = body(&h.request("GET", "/api/sessions", &get, b""));
    assert_eq!(rows[0]["pending_nonce"], nonce);
    let path = h.dir.path().join("state/session-01.json");
    let mut value: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    value["applied_nonce"] = json!(nonce);
    fs::write(path, serde_json::to_vec(&value).unwrap()).unwrap();
    let detail = body(&h.request("GET", "/api/sessions/session-01", &get, b""));
    assert_eq!(detail["applied_nonce"], nonce);
    assert!(detail["pending_nonce"].is_null());
    assert_status(
        &h.request("DELETE", "/api/sessions/session-01", &get, b""),
        405,
    );
    let log = fs::read_to_string(h.dir.path().join("server.log")).unwrap();
    assert!(log.contains("login success ip=127.0.0.1"));
    assert!(log.contains(&format!(
        "settings_write session_id=session-01 nonce={nonce}"
    )));
    assert!(!log.contains(&h.token));
    assert!(!log.contains(cookie.split_once('=').unwrap().1));
}

#[test]
fn http_rate_limit_does_not_trust_forwarded_ip() {
    let h = Harness::new();
    for i in 0..5 {
        let ip = format!("100.64.0.{i}");
        assert_status(
            &h.request(
                "POST",
                "/login",
                &[
                    ("Content-Type", "application/x-www-form-urlencoded"),
                    ("X-Forwarded-For", &ip),
                ],
                b"token=wrong",
            ),
            401,
        );
    }
    assert_status(
        &h.request(
            "POST",
            "/login",
            &[("Content-Type", "application/x-www-form-urlencoded")],
            format!("token={}", h.token).as_bytes(),
        ),
        429,
    );
    let log = fs::read_to_string(h.dir.path().join("server.log")).unwrap();
    assert_eq!(log.matches("login fail ip=127.0.0.1").count(), 5);
    assert!(!log.contains("wrong"));
    assert!(!log.contains(&h.token));
}

#[test]
fn http_body_limit_and_invalid_cookie() {
    let h = Harness::new();
    let cookie = h.login();
    let headers = [
        ("Cookie", cookie.as_str()),
        ("X-WPW", "1"),
        ("Content-Type", "application/json"),
    ];
    assert_status(
        &h.request(
            "POST",
            "/api/sessions/session-01",
            &headers,
            &vec![b' '; MAX_BODY + 1],
        ),
        413,
    );
    let mut exact = serde_json::to_vec(&good()).unwrap();
    exact.resize(MAX_BODY, b' ');
    assert_status(
        &h.request("POST", "/api/sessions/session-01", &headers, &exact),
        200,
    );
    assert_status(
        &h.request(
            "GET",
            "/api/sessions",
            &[("Cookie", "wpw_session=forged")],
            b"",
        ),
        401,
    );
    assert_status(
        &h.request(
            "POST",
            "/api/sessions/session-01",
            &[("Content-Type", "application/json"), ("X-WPW", "1")],
            &exact,
        ),
        401,
    );
}

#[test]
fn http_chunked_body_limit_and_duplicate_security_headers() {
    let h = Harness::new();
    let cookie = h.login();
    let payload = serde_json::to_vec(&good()).unwrap();
    let headers = [
        ("Cookie", cookie.as_str()),
        ("Content-Type", "application/json"),
        ("X-WPW", "1"),
        ("X-WPW", "1"),
    ];
    assert_status(
        &h.request("POST", "/api/sessions/session-01", &headers, &payload),
        403,
    );
    assert_status(
        &h.request(
            "GET",
            "/api/sessions",
            &[("Cookie", &cookie), ("Cookie", &cookie)],
            b"",
        ),
        401,
    );
    let mut stream = TcpStream::connect(h.addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    write!(stream, "POST /api/sessions/session-01 HTTP/1.1\r\nHost: {}\r\nConnection: close\r\nCookie: {cookie}\r\nX-WPW: 1\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n", h.addr, MAX_BODY + 1).unwrap();
    stream.write_all(&vec![b' '; MAX_BODY + 1]).unwrap();
    stream.write_all(b"\r\n0\r\n\r\n").unwrap();
    stream.flush().unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).unwrap();
    assert_status(&reply, 413);
}

#[test]
fn cli_setup_stays_in_temporary_profile() {
    let dir = TempDir::new().unwrap();
    let binary = env!("CARGO_BIN_EXE_worker-panel-web");
    let check = std::process::Command::new(binary)
        .arg("check")
        .env("WF_HOME", dir.path())
        .output()
        .unwrap();
    assert!(check.status.success());
    assert!(String::from_utf8_lossy(&check.stdout).contains("bind=127.0.0.1:8765"));
    let token = std::process::Command::new(binary)
        .arg("token-path")
        .env("WF_HOME", dir.path())
        .output()
        .unwrap();
    assert!(token.status.success());
    assert!(String::from_utf8_lossy(&token.stdout).contains("access.token"));
    assert!(!dir.path().join("state/panel/access.token").exists());
}

#[cfg(windows)]
#[test]
fn windows_mutex_refuses_second_instance_and_executable_is_windowless() {
    let _serial = CLI_SERVE_LOCK.lock().unwrap();
    use windows_sys::Win32::{Foundation::CloseHandle, System::Threading::CreateMutexW};
    let dir = TempDir::new().unwrap();
    let name = worker_panel_web::config::instance_mutex_name(dir.path()).unwrap();
    // SAFETY: valid NUL-terminated UTF-16 name, owned handle is closed after child returns.
    let handle = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
    assert!(!handle.is_null());
    let binary = env!("CARGO_BIN_EXE_worker-panel-web");
    let mut child = TestServer::start(dir.path());
    let deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        if let Some(status) = child.0.try_wait().unwrap() {
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "mutex conflict must stop startup"
        );
        thread::sleep(Duration::from_millis(20));
    };
    unsafe {
        CloseHandle(handle);
    }
    assert!(!status.success());
    let mut stderr = String::new();
    child
        .0
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    assert!(stderr.contains("already running"));
    let failure_log =
        fs::read_to_string(dir.path().join("state/panel/worker-panel-web.log")).unwrap();
    assert!(failure_log.contains("serve failure: worker-panel-web is already running"));
    assert!(!dir.path().join("state/panel/config.json").exists());
    let exe = fs::read(binary).unwrap();
    let pe = u32::from_le_bytes(exe[0x3c..0x40].try_into().unwrap()) as usize;
    assert_eq!(&exe[pe..pe + 4], b"PE\0\0");
    let subsystem = u16::from_le_bytes(exe[pe + 24 + 68..pe + 24 + 70].try_into().unwrap());
    assert_eq!(subsystem, 2, "IMAGE_SUBSYSTEM_WINDOWS_GUI");
}

#[test]
fn stalled_body_does_not_delay_another_client_and_returns_408() {
    let h = Harness::new();
    let mut stalled = TcpStream::connect(h.addr).unwrap();
    stalled
        .set_read_timeout(Some(BODY_DEADLINE + Duration::from_secs(3)))
        .unwrap();
    write!(stalled, "POST /login HTTP/1.1\r\nHost: {}\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: 50\r\nConnection: close\r\n\r\n", h.addr).unwrap();
    stalled.flush().unwrap();
    let stalled_at = Instant::now();
    thread::sleep(Duration::from_millis(100));
    let normal_at = Instant::now();
    assert_status(&h.request("GET", "/login", &[], b""), 200);
    assert!(
        normal_at.elapsed() < Duration::from_secs(2),
        "a stalled client delayed another connection"
    );
    // A byte arriving late must not reset the total body deadline.
    thread::sleep(Duration::from_millis(100));
    stalled.write_all(b"t").unwrap();
    let mut reply = String::new();
    stalled.read_to_string(&mut reply).unwrap();
    assert_status(&reply, 408);
    assert!(stalled_at.elapsed() >= BODY_DEADLINE - Duration::from_millis(100));
    assert!(stalled_at.elapsed() < BODY_DEADLINE + Duration::from_secs(2));
    assert_status(&h.request("GET", "/login", &[], b""), 200);
}

#[test]
fn four_connections_per_ip_are_admitted_and_capacity_is_reclaimed() {
    let h = Harness::new();
    let mut streams = Vec::new();
    for _ in 0..4 {
        let mut stream = TcpStream::connect(h.addr).unwrap();
        write!(
            stream,
            "POST /login HTTP/1.1\r\nHost: {}\r\nContent-Length: 50\r\n\r\n",
            h.addr
        )
        .unwrap();
        streams.push(stream);
    }
    thread::sleep(Duration::from_millis(100));
    let mut rejected = TcpStream::connect(h.addr).unwrap();
    rejected
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let sent = write!(rejected, "GET /login HTTP/1.1\r\nHost: {}\r\n\r\n", h.addr);
    if let Err(error) = sent {
        assert_eq!(error.kind(), std::io::ErrorKind::ConnectionReset);
    }
    let mut refusal = String::new();
    // Rejection happens before HTTP parsing; unread inbound bytes can cause a TCP reset.
    if let Err(error) = rejected.read_to_string(&mut refusal) {
        assert_eq!(error.kind(), std::io::ErrorKind::ConnectionReset);
    }
    if !refusal.is_empty() {
        assert_status(&refusal, 429);
    }
    drop(rejected);
    drop(streams);
    thread::sleep(Duration::from_millis(100));
    assert_status(&h.request("GET", "/login", &[], b""), 200);
}

#[test]
fn host_and_post_origin_are_exact_and_checked_before_body_read() {
    let h = Harness::new();
    for host in ["evil.example", "localhost:8765", "127.0.0.1", "127.0.0.1:1"] {
        assert_status(&h.request("GET", "/login", &[("Host", host)], b""), 421);
    }
    let origin = format!("http://{}", h.addr);
    let token_body = format!("token={}", h.token);
    for origin in [
        "http://evil.example",
        "null",
        &format!("https://{}", h.addr),
        &format!("{origin}/"),
    ] {
        assert_status(
            &h.request(
                "POST",
                "/login",
                &[
                    ("Content-Type", "application/x-www-form-urlencoded"),
                    ("Origin", origin),
                ],
                token_body.as_bytes(),
            ),
            403,
        );
    }
    assert_status(
        &h.request(
            "POST",
            "/login",
            &[
                ("Content-Type", "application/x-www-form-urlencoded"),
                ("Origin", &origin),
            ],
            token_body.as_bytes(),
        ),
        303,
    );
    assert_status(
        &h.request(
            "POST",
            "/login",
            &[("Origin", &origin), ("Origin", &origin)],
            b"",
        ),
        403,
    );
    let cookie = h.login();
    let headers = [
        ("Cookie", cookie.as_str()),
        ("Content-Type", "application/json"),
        ("X-WPW", "1"),
        ("Origin", "http://evil.example"),
    ];
    assert_status(
        &h.request(
            "POST",
            "/api/sessions/session-01",
            &headers,
            &serde_json::to_vec(&good()).unwrap(),
        ),
        403,
    );
    assert!(!h.dir.path().join("inbox/session-01.json").exists());
    let mut stalled = TcpStream::connect(h.addr).unwrap();
    stalled
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    write!(stalled, "POST /login HTTP/1.1\r\nHost: {}\r\nOrigin: http://evil.example\r\nContent-Length: 50\r\n\r\n", h.addr).unwrap();
    let mut reply = String::new();
    stalled.read_to_string(&mut reply).unwrap();
    assert_status(&reply, 403);
}

#[test]
fn exact_alias_requires_its_own_origin() {
    let alias = "pc.tail.ts.net:8765";
    let h = Harness::with_hosts(vec![alias.into()]);
    assert_status(&h.request("GET", "/login", &[("Host", alias)], b""), 200);
    for near in [
        "PC.tail.ts.net:8765",
        "pc.tail.ts.net",
        "pc.tail.ts.net:8766",
    ] {
        assert_status(&h.request("GET", "/login", &[("Host", near)], b""), 421);
    }
    let bound_origin = format!("http://{}", h.addr);
    let alias_origin = format!("http://{alias}");
    for (origin, status) in [(&bound_origin, 403), (&alias_origin, 303)] {
        assert_status(
            &h.request(
                "POST",
                "/login",
                &[
                    ("Host", alias),
                    ("Origin", origin),
                    ("Content-Type", "application/x-www-form-urlencoded"),
                ],
                format!("token={}", h.token).as_bytes(),
            ),
            status,
        );
    }
}

#[test]
fn idle_connections_leave_peer_capacity_and_expire_at_head_deadline() {
    use worker_panel_web::server::{HEAD_DEADLINE, MAX_PER_IP};
    let h = Harness::new();
    let start = Instant::now();
    let mut idle: Vec<_> = (0..MAX_PER_IP)
        .map(|_| TcpStream::connect(h.addr).unwrap())
        .collect();
    assert_status(&h.request("GET", "/login", &[], b""), 200);
    // A partial head has the same absolute deadline as a preconnect.
    idle[0].write_all(b"GET /login HTTP/1.1\r\n").unwrap();
    for mut stream in idle {
        stream
            .set_read_timeout(Some(HEAD_DEADLINE + Duration::from_secs(3)))
            .unwrap();
        let mut response = Vec::new();
        if let Err(e) = stream.read_to_end(&mut response) {
            assert_eq!(e.kind(), std::io::ErrorKind::ConnectionReset);
        }
    }
    assert!(start.elapsed() >= HEAD_DEADLINE - Duration::from_millis(100));
    assert!(start.elapsed() < HEAD_DEADLINE + Duration::from_secs(3));
}

#[test]
fn eight_pre_line_sockets_leave_capacity_for_another_logged_in_peer() {
    use tokio::io::AsyncReadExt;
    let h = Harness::new();
    let cookie = h.login();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let guest = async |octet: u8| {
                let socket = tokio::net::TcpSocket::new_v4().unwrap();
                socket
                    .bind(SocketAddr::from(([127, 0, 0, octet], 0)))
                    .unwrap();
                socket.connect(h.addr).await.unwrap()
            };
            let mut idle = Vec::new();
            for _ in 0..8 {
                idle.push(guest(2).await);
            }
            let mut excess = guest(2).await;
            let mut response = String::new();
            tokio::time::timeout(Duration::from_secs(2), excess.read_to_string(&mut response))
                .await
                .expect("ninth socket must close before head timeout")
                .unwrap();
            if !response.is_empty() {
                assert_status(&response, 429);
            }
            // Fill the rest of the 28 guest slots using distinct loopback peers.
            let mut other_guests = Vec::new();
            for (ip, count) in [(3, 8), (4, 8), (5, 4)] {
                for _ in 0..count {
                    other_guests.push(guest(ip).await);
                }
            }
            response.clear();
            tokio::time::timeout(
                Duration::from_secs(2),
                guest(6).await.read_to_string(&mut response),
            )
            .await
            .expect("only session holders can use the reserve")
            .unwrap();
            if !response.is_empty() {
                assert_status(&response, 429);
            }
            assert_status(
                &h.request("GET", "/api/sessions", &[("Cookie", &cookie)], b""),
                200,
            );
            // All eight admitted sockets can subsequently send a complete request line.
            for mut client in idle {
                use tokio::io::AsyncWriteExt;
                client
                    .write_all(
                        format!(
                            "GET /login HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
                            h.addr
                        )
                        .as_bytes(),
                    )
                    .await
                    .unwrap();
                let mut reply = String::new();
                client.read_to_string(&mut reply).await.unwrap();
                assert_status(&reply, 200);
            }
        });
}

#[test]
fn fallback_rotation_replaces_archive_and_preserves_full_log() {
    let dir = TempDir::new().unwrap();
    let active = dir.path().join("panel.log");
    let fallback = dir.path().join("panel.log.fallback");
    let archive = dir.path().join("panel.log.fallback.1");
    let full = vec![b'x'; LOG_CAP as usize];
    fs::write(&active, &full).unwrap();
    fs::create_dir(dir.path().join("panel.log.1")).unwrap();
    fs::write(&fallback, &full).unwrap();
    fs::write(&archive, b"previous archive").unwrap();
    Logger::new(active.clone()).event("new event").unwrap();
    assert_eq!(fs::read(&active).unwrap(), full);
    assert_eq!(fs::read(&archive).unwrap(), full);
    let current = fs::read_to_string(&fallback).unwrap();
    assert!(current.contains("log rotation failed") && current.contains("new event"));
    assert!(current.len() < LOG_CAP as usize);
}

#[test]
fn failed_rotation_keeps_logins_audited_and_logs_bounded() {
    let h = Harness::new();
    h.login();
    let active = h.dir.path().join("server.log");
    let fallback = h.dir.path().join("server.log.fallback");
    OpenOptions::new()
        .write(true)
        .open(&active)
        .unwrap()
        .set_len(LOG_CAP)
        .unwrap();
    fs::create_dir(h.dir.path().join("server.log.1")).unwrap();
    fs::write(&fallback, vec![b' '; LOG_CAP as usize]).unwrap();
    let cookie = h.login();
    assert_status(
        &h.request("GET", "/api/sessions", &[("Cookie", &cookie)], b""),
        200,
    );
    assert_status(
        &h.request(
            "POST",
            "/login",
            &[("Content-Type", "application/x-www-form-urlencoded")],
            b"token=wrong",
        ),
        401,
    );
    let log = fs::read_to_string(&fallback).unwrap();
    assert!(log.contains("log rotation failed"));
    assert!(log.contains("login success") && log.contains("login fail"));
    assert!(!log.contains(&h.token) && !log.contains(cookie.split_once('=').unwrap().1));
    assert!(log.len() as u64 <= LOG_CAP);
    assert_eq!(fs::metadata(active).unwrap().len(), LOG_CAP);
}

#[test]
fn session_list_retries_then_logs_only_the_skipped_filename() {
    let h = Harness::new();
    let cookie = h.login();
    let path = h.dir.path().join("state/session-01.json");
    let complete = fs::read(&path).unwrap();
    fs::write(&path, b"{").unwrap();
    fs::write(
        h.dir.path().join("state/broken-01.json"),
        b"private-file-contents",
    )
    .unwrap();
    let writer = thread::spawn(move || {
        thread::sleep(Duration::from_millis(10));
        fs::write(path, complete).unwrap();
    });
    let rows = body(&h.request("GET", "/api/sessions", &[("Cookie", &cookie)], b""));
    writer.join().unwrap();
    assert_eq!(rows.as_array().unwrap().len(), 1);
    assert_eq!(rows[0]["session_id"], "session-01");
    let log = fs::read_to_string(h.dir.path().join("server.log")).unwrap();
    assert_eq!(
        log.matches("session list skipped file=broken-01.json")
            .count(),
        1
    );
    assert!(!log.contains("private-file-contents") && !log.contains("session-01.json"));
}

#[test]
fn state_defaults_and_apply_error_are_exposed_but_posts_stay_strict() {
    let h = Harness::new();
    let path = h.dir.path().join("state/session-01.json");
    let mut state: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    state["settings"].as_object_mut().unwrap().remove("mode");
    state["settings"]
        .as_object_mut()
        .unwrap()
        .remove("workflow");
    state["apply_error"] = json!("mod rejected request <script>do not execute</script>");
    fs::write(&path, serde_json::to_vec(&state).unwrap()).unwrap();
    let cookie = h.login();
    let detail = body(&h.request(
        "GET",
        "/api/sessions/session-01",
        &[("Cookie", &cookie)],
        b"",
    ));
    assert_eq!(detail["settings"]["mode"], "general");
    assert_eq!(detail["settings"]["workflow"], "revision");
    assert_eq!(detail["apply_error"], state["apply_error"]);
    let rows = body(&h.request("GET", "/api/sessions", &[("Cookie", &cookie)], b""));
    assert_eq!(rows.as_array().unwrap().len(), 1);
    assert_eq!(rows[0]["apply_error"], state["apply_error"]);
    assert_status(
        &h.request(
            "POST",
            "/api/sessions/session-01",
            &[
                ("Cookie", &cookie),
                ("X-WPW", "1"),
                ("Content-Type", "application/json"),
            ],
            &serde_json::to_vec(&state["settings"]).unwrap(),
        ),
        400,
    );
    state["apply_error"] = Value::Null;
    fs::write(&path, serde_json::to_vec(&state).unwrap()).unwrap();
    assert!(
        Store::new(h.dir.path().into())
            .detail("session-01")
            .unwrap()
            .state
            .apply_error
            .is_none()
    );
    state["apply_error"] = json!(42);
    fs::write(&path, serde_json::to_vec(&state).unwrap()).unwrap();
    assert!(
        Store::new(h.dir.path().into())
            .detail("session-01")
            .is_err()
    );
    state["apply_error"] = Value::Null;
    state["settings"]["mode"] = Value::Null;
    fs::write(&path, serde_json::to_vec(&state).unwrap()).unwrap();
    assert!(
        Store::new(h.dir.path().into())
            .detail("session-01")
            .is_err()
    );
}

#[test]
fn rate_limited_logs_are_coalesced_per_ip_per_window() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("log");
    let logger = Logger::new(path.clone());
    let now = Instant::now();
    let ip = "127.0.0.1".parse().unwrap();
    for _ in 0..50 {
        logger.rate_limited(ip, now).unwrap();
    }
    logger
        .rate_limited(ip, now + RATE_WINDOW - Duration::from_nanos(1))
        .unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap().lines().count(), 1);
    logger
        .rate_limited("127.0.0.2".parse().unwrap(), now)
        .unwrap();
    logger.rate_limited(ip, now + RATE_WINDOW).unwrap();
    assert_eq!(fs::read_to_string(path).unwrap().lines().count(), 3);
    let h = Harness::new();
    for _ in 0..5 {
        assert_status(
            &h.request(
                "POST",
                "/login",
                &[("Content-Type", "application/x-www-form-urlencoded")],
                b"token=wrong",
            ),
            401,
        );
    }
    for _ in 0..20 {
        assert_status(
            &h.request(
                "POST",
                "/login",
                &[("Content-Type", "application/x-www-form-urlencoded")],
                b"token=wrong",
            ),
            429,
        );
    }
    assert_eq!(
        fs::read_to_string(h.dir.path().join("server.log"))
            .unwrap()
            .matches("rate_limited ip=127.0.0.1")
            .count(),
        1
    );
}

#[test]
fn logout_requires_session_csrf_and_revokes_only_that_session() {
    let h = Harness::new();
    let cookie = h.login();
    let other = h.login();
    assert_status(
        &h.request(
            "POST",
            "/logout",
            &[("X-WPW", "1"), ("Content-Type", "application/json")],
            b"{}",
        ),
        401,
    );
    assert_status(
        &h.request("POST", "/logout", &[("Cookie", &cookie)], b"{}"),
        403,
    );
    assert_status(
        &h.request(
            "POST",
            "/logout",
            &[
                ("Cookie", &cookie),
                ("X-WPW", "1"),
                ("Content-Type", "text/plain"),
            ],
            b"{}",
        ),
        403,
    );
    assert_status(
        &h.request("GET", "/api/sessions", &[("Cookie", &cookie)], b""),
        200,
    );
    let reply = h.request(
        "POST",
        "/logout",
        &[
            ("Cookie", &cookie),
            ("X-WPW", "1"),
            ("Content-Type", "application/json"),
        ],
        b"{}",
    );
    assert_status(&reply, 200);
    assert!(reply.contains("wpw_session=; HttpOnly; SameSite=Strict; Path=/; Max-Age=0"));
    assert_status(
        &h.request("GET", "/api/sessions", &[("Cookie", &cookie)], b""),
        401,
    );
    assert_status(
        &h.request("GET", "/api/sessions", &[("Cookie", &other)], b""),
        200,
    );
}

#[test]
fn serve_logs_token_recovery_and_retries_the_configured_bind() {
    let _serial = CLI_SERVE_LOCK.lock().unwrap();
    let dir = TempDir::new().unwrap();
    let mut config = Config::load(dir.path()).unwrap();
    let occupied = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = occupied.local_addr().unwrap();
    config.bind = address.to_string();
    let expected_error = TcpListener::bind(address).unwrap_err().to_string();
    fs::write(
        dir.path().join("state/panel/config.json"),
        serde_json::to_vec(&config).unwrap(),
    )
    .unwrap();
    fs::write(&config.token_file, []).unwrap();
    let mut server = TestServer::start(dir.path());
    let log_path = dir.path().join("state/panel/worker-panel-web.log");
    let deadline = Instant::now() + Duration::from_secs(8);
    let log = loop {
        let log = fs::read_to_string(&log_path).unwrap_or_default();
        if log.contains("retry in 1s") {
            break log;
        }
        assert!(
            server.0.try_wait().unwrap().is_none() && Instant::now() < deadline,
            "{log}"
        );
        thread::sleep(Duration::from_millis(20));
    };
    let token = fs::read_to_string(&config.token_file).unwrap();
    assert_eq!(token.len(), 64);
    assert!(log.contains("token regenerated"));
    assert!(
        log.contains(&format!("bind {address} failed: {expected_error}")),
        "{log}"
    );
    assert!(!log.contains(&token));
    drop(occupied);
    let mut stream = loop {
        if let Ok(stream) = TcpStream::connect_timeout(&address, Duration::from_millis(150)) {
            break stream;
        }
        assert!(server.0.try_wait().unwrap().is_none() && Instant::now() < deadline);
        thread::sleep(Duration::from_millis(25));
    };
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    write!(
        stream,
        "GET /login HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).unwrap();
    assert_status(&reply, 200);
}

#[test]
fn session_list_passes_the_project_through_and_null_for_older_mirrors() {
    let dir = TempDir::new().unwrap();
    let store = Store::new(dir.path().into());
    state(dir.path(), "older-01", Duration::from_secs(60));
    state(dir.path(), "newer-01", Duration::from_secs(30));
    state(dir.path(), "scratch1", Duration::ZERO);
    for (id, project) in [("newer-01", "설계 스튜디오 예시"), ("scratch1", "")] {
        let path = dir.path().join(format!("state/{id}.json"));
        let mut value: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        value["project"] = json!(project);
        fs::write(path, serde_json::to_vec(&value).unwrap()).unwrap();
    }
    let rows = store.list(SystemTime::now()).unwrap();
    let wire: Vec<Value> = rows
        .iter()
        .map(|r| serde_json::to_value(r).unwrap())
        .collect();
    let by_id = |id: &str| wire.iter().find(|r| r["session_id"] == id).unwrap().clone();
    assert_eq!(by_id("newer-01")["project"], "설계 스튜디오 예시");
    assert_eq!(by_id("scratch1")["project"], "");
    assert!(by_id("older-01")["project"].is_null());
    assert_eq!(
        store.detail("newer-01").unwrap().state.project.as_deref(),
        Some("설계 스튜디오 예시")
    );
}

#[test]
fn session_list_uses_the_app_index_for_titles_folders_and_unmirrored_sessions() {
    let dir = TempDir::new().unwrap();
    let store = Store::new(dir.path().into());
    let now = SystemTime::now();
    // Mirrored with a stale label and project; the app has since renamed and moved it.
    state(dir.path(), "mirrored", Duration::from_secs(600));
    // Mirrored, but the app no longer lists it (deleted), or lists it archived.
    state(dir.path(), "gone-0001", Duration::from_secs(300));
    state(dir.path(), "archived1", Duration::from_secs(200));
    let app = |id: &str, title: &str, cwd: &str, ago: u64| AppSession {
        session_id: id.into(),
        title: title.into(),
        cwd: cwd.into(),
        last_activity: now - Duration::from_secs(ago),
        archived: false,
    };
    let sessions = [
        app("mirrored", "새 이름", r"samples/team-one/demo", 60),
        app(
            "no-state1",
            "",
            r"samples/scratch-workspaces/a/b/scratch-example",
            30,
        ),
        app("same-name", "Other demo", r"samples/team-two/demo", 900),
        AppSession {
            archived: true,
            ..app("archived1", "보관됨", r"samples/demo", 100)
        },
    ];
    let rows = store.list_sessions(Some(&sessions), now, |_| {}).unwrap();
    let ids: Vec<_> = rows.iter().map(|r| r.session_id.as_str()).collect();
    assert_eq!(ids, ["no-state1", "mirrored", "same-name"]);
    let row = |id: &str| rows.iter().find(|r| r.session_id == id).unwrap();
    assert_eq!(row("mirrored").label, "새 이름");
    assert_eq!(row("mirrored").project.as_deref(), Some("demo (team-one)"));
    assert!(row("mirrored").has_state);
    assert_eq!(row("no-state1").label, "세션 no-state");
    assert_eq!(row("no-state1").project.as_deref(), Some(""));
    assert!(!row("no-state1").has_state);
    assert_eq!(row("same-name").project.as_deref(), Some("demo (team-two)"));
    // An index that reads nothing, or none at all: the mirrors alone, as before.
    for plain in [
        store.list_sessions(Some(&[]), now, |_| {}).unwrap(),
        store.list(now).unwrap(),
    ] {
        assert_eq!(plain.len(), 3);
        assert!(plain.iter().all(|r| r.has_state));
    }
}

#[test]
fn a_listed_session_keeps_settings_from_an_old_mirror() {
    let dir = TempDir::new().unwrap();
    let store = Store::new(dir.path().into());
    let now = SystemTime::now();
    state(
        dir.path(),
        "old-mirr1",
        RECENT + Duration::from_secs(86_400),
    );
    let listed = [AppSession {
        session_id: "old-mirr1".into(),
        title: "오래 전 설정".into(),
        cwd: String::new(),
        last_activity: now - Duration::from_secs(60),
        archived: false,
    }];
    let rows = store.list_sessions(Some(&listed), now, |_| {}).unwrap();
    assert_eq!(rows.len(), 1);
    assert!(rows[0].has_state);
    // Standing alone, the same mirror is past the window.
    assert!(store.list(now).unwrap().is_empty());
}

#[test]
fn preset_model_save_and_reset_use_the_preset_write_policy() {
    let h = Harness::new();
    let dir = h.dir.path().join("presets");
    fs::create_dir(&dir).unwrap();
    let source = include_str!("../../../core/presets/standard.toml");
    fs::write(dir.join("standard.toml"), source).unwrap();
    let cookie = h.login();
    let route = "/api/presets/models";
    let save = br#"{"name":"standard","main_provider":"gpt","main_model":"low","main_effort":"max","claude_slots":[],"gpt_slots":["low"]}"#;
    let reset = br#"{"name":"standard","reset":true}"#;
    let path = h.dir.path().join("state/panel/preset-overrides.json");
    for payload in [save.as_slice(), reset.as_slice()] {
        let before = fs::read(&path).ok();
        assert_status(&h.request("POST", route, &[], payload), 401);
        assert_status(
            &h.request(
                "POST",
                route,
                &[("Cookie", &cookie), ("Content-Type", "application/json")],
                payload,
            ),
            403,
        );
        assert_status(
            &h.request(
                "POST",
                route,
                &[("Cookie", &cookie), ("X-WPW", "1")],
                payload,
            ),
            403,
        );
        let mut headers = post_headers(&cookie).to_vec();
        headers.push(("Origin", "http://other.example"));
        assert_status(&h.request("POST", route, &headers, payload), 403);
        assert_eq!(fs::read(&path).ok(), before);
        let reply = h.request("POST", route, &post_headers(&cookie), payload);
        assert_status(&reply, 200);
        assert_eq!(body(&reply)["reapplied"], false);
        let info = body(&h.request("GET", "/api/presets", &post_headers(&cookie), b""));
        assert_eq!(info["presets"]["standard"]["overridden"], payload == save);
    }
    let mut invalid_body: Value = serde_json::from_slice(save).unwrap();
    invalid_body["main_model"] = json!("missing");
    let invalid = h.request(
        "POST",
        route,
        &post_headers(&cookie),
        invalid_body.to_string().as_bytes(),
    );
    assert_status(&invalid, 400);
    assert!(invalid.contains("unknown gpt model alias"));
    fs::write(&path, b"corrupt").unwrap();
    let original = h.dir.path().join("before-recovery");
    fs::hard_link(&path, &original).unwrap();
    let headers = post_headers(&cookie);
    assert!(body(&h.request("GET", "/api/presets", &headers, b""))["warning"].is_string());
    let apply = h.request("POST", "/api/presets", &headers, br#"{"name":"standard"}"#);
    assert_status(&apply, 200);
    assert!(body(&apply)["warning"].is_string());
    let conflict = h.request("POST", route, &headers, save);
    assert_status(&conflict, 409);
    assert!(
        body(&conflict)["error"]
            .as_str()
            .unwrap()
            .contains("전체 초기화")
    );
    assert_eq!(fs::read(&path).unwrap(), b"corrupt");
    for bad in [
        r#"{"reset_all":false}"#,
        r#"{"reset_all":true,"name":null}"#,
        r#"{"reset_all":true,"main_model":"low"}"#,
    ] {
        assert_status(&h.request("POST", route, &headers, bad.as_bytes()), 400);
    }
    assert_status(
        &h.request("POST", route, &headers, br#"{"reset_all":true}"#),
        200,
    );
    assert_eq!(fs::read(&original).unwrap(), b"corrupt");
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(path).unwrap()).unwrap(),
        json!({})
    );
    assert!(body(&h.request("GET", "/api/presets", &headers, b""))["warning"].is_null());
    assert_eq!(
        fs::read_to_string(dir.join("standard.toml")).unwrap(),
        source
    );
}

#[test]
fn preset_selection_resolves_aliases_and_only_accepts_installed_names() {
    let h = Harness::new();
    let dir = h.dir.path().join("presets");
    fs::create_dir(&dir).unwrap();
    fs::write(
        dir.join("models.toml"),
        "[gpt]\nmid=\"sample-model\"\n[claude]\nsmall=\"sample-small\"",
    )
    .unwrap();
    fs::write(dir.join("example.toml"), "main_provider='gpt'\nmain_model='mid'\nmain_effort='high'\nclaude_slots=['small']\ngpt_slots=['mid']\ndebate_max_rounds=2\nreviewers=1\ncritic_policy='always'\nstudy_cross_solve_rate=0.5").unwrap();
    let route = "/api/presets";
    assert_status(&h.request("GET", route, &[], b""), 401);
    let cookie = h.login();
    let headers = post_headers(&cookie);
    let list = body(&h.request("GET", route, &headers, b""));
    assert_eq!(list["names"], json!(["example"]));
    assert!(list["selected"].is_null());
    for bad in ["models", "../example", "missing"] {
        assert_status(
            &h.request(
                "POST",
                route,
                &headers,
                json!({"name":bad}).to_string().as_bytes(),
            ),
            400,
        );
    }
    assert_status(
        &h.request(
            "POST",
            route,
            &[("Cookie", &cookie)],
            br#"{"name":"example"}"#,
        ),
        403,
    );
    // A non-browser client can omit Origin, but JSON alone cannot authorize a write.
    assert_status(
        &h.request(
            "POST",
            route,
            &[("Cookie", &cookie), ("Content-Type", "application/json")],
            br#"{"name":"example"}"#,
        ),
        403,
    );
    assert!(!h.dir.path().join("panel/preset.json").exists());
    let reply = h.request("POST", route, &headers, br#"{"name":"example"}"#);
    assert_status(&reply, 200);
    let bytes = fs::read(h.dir.path().join("panel/preset.json")).unwrap();
    assert_eq!(
        bytes,
        br#"{
  "claude_slots": [
    "sample-small"
  ],
  "critic_policy": "always",
  "debate_max_rounds": 2,
  "gpt_slots": [
    "sample-model"
  ],
  "main_effort": "high",
  "main_model": "sample-model",
  "main_provider": "gpt",
  "name": "example",
  "reviewers": 1,
  "study_cross_solve_rate": 0.5
}
"#
    );
    let saved: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(saved, body(&reply));
    assert_eq!(saved["main_model"], "sample-model");
    assert_eq!(saved["claude_slots"], json!(["sample-small"]));
    assert_eq!(saved["gpt_slots"], json!(["sample-model"]));
    assert_eq!(
        body(&h.request("GET", route, &headers, b""))["selected"],
        "example"
    );

    let installed = dir.join("example.toml");
    let selected = h.dir.path().join("panel/preset.json");
    let original = fs::read_to_string(&installed).unwrap();
    let original_saved = fs::read(&selected).unwrap();
    for (from, to, error) in [
        ("reviewers=1", "reviewers=0", "reviewers"),
        (
            "debate_max_rounds=2",
            "debate_max_rounds=4",
            "debate_max_rounds",
        ),
        (
            "debate_max_rounds=2",
            "debate_max_rounds=0",
            "debate_max_rounds",
        ),
        ("'always'", "'never'", "never"),
        (
            "reviewers=1",
            "reviewers=1\ncross_review=false",
            "cross_review",
        ),
        (
            "claude_slots=['small']\ngpt_slots=['mid']",
            "claude_slots=[]\ngpt_slots=[]",
            "worker slot",
        ),
    ] {
        assert!(original.contains(from));
        fs::write(&installed, original.replace(from, to)).unwrap();
        for response in [
            h.request("GET", route, &headers, b""),
            h.request("POST", route, &headers, br#"{"name":"example"}"#),
        ] {
            assert_status(&response, 400);
            assert!(response.contains(error), "{response}");
        }
        assert_eq!(fs::read(&selected).unwrap(), original_saved);
    }
    fs::write(installed, original).unwrap();
    let mut invalid_saved = saved;
    invalid_saved["reviewers"] = json!(0);
    fs::write(selected, invalid_saved.to_string()).unwrap();
    let invalid = h.request("GET", route, &headers, b"");
    assert_status(&invalid, 400);
    assert!(invalid.contains("reviewers"));
}

#[test]
fn session_with_removed_model_keys_can_be_opened_and_repaired() {
    let h = Harness::new();
    let headers_cookie = h.login();
    let headers = post_headers(&headers_cookie);
    let dir = h.dir.path().join("presets");
    fs::create_dir(&dir).unwrap();
    fs::write(
        dir.join("models.toml"),
        "[claude]\nsonnet=\"small\"\n[gpt]\nmid=\"balanced\"",
    )
    .unwrap();
    let rows = body(&h.request("GET", "/api/sessions", &headers, b""));
    assert!(
        rows.as_array()
            .unwrap()
            .iter()
            .any(|s| s["session_id"] == "session-01" && s["has_state"] == true)
    );
    let route = "/api/sessions/session-01";
    let detail = body(&h.request("GET", route, &headers, b""));
    let mut settings = detail["settings"].clone();
    assert_eq!(settings["main"]["model"], "opus");
    assert_eq!(settings["gpt"][0]["model"], "high");
    assert_status(
        &h.request("POST", route, &headers, settings.to_string().as_bytes()),
        400,
    );
    settings["main"]["model"] = json!("sonnet");
    settings["gpt"][0]["model"] = json!("mid");
    assert_status(
        &h.request("POST", route, &headers, settings.to_string().as_bytes()),
        200,
    );
}

#[test]
fn registry_and_default_slots_round_trip_and_reject_invalid_updates() {
    let h = Harness::new();
    let route = "/api/sessions/default";
    let models = "/api/models";
    assert_status(&h.request("GET", models, &[], b""), 401);
    assert_status(&h.request("GET", route, &[], b""), 401);
    let cookie = h.login();
    let headers = post_headers(&cookie);
    let bundled: toml::Value =
        toml::from_str(include_str!("../../../core/presets/models.toml")).unwrap();
    let fallback = body(&h.request("GET", models, &headers, b""));
    assert_eq!(fallback, serde_json::to_value(bundled).unwrap());
    let dir = h.dir.path().join("presets");
    fs::create_dir(&dir).unwrap();
    for invalid in [
        "[gpt]\nmid='balanced'\n[claude]",
        "[claude]\n[gpt]\n[other]",
        "[claude]\n[gpt]\nmid=\"model/id\"",
        "[claude]\n[gpt]\nmid=\"m\\u0069d\"",
        "[claude]\n[gpt]\n\"mid\"=\"id\"",
        "[claude]\n[gpt]\nmid=\"\"",
        "[claude]\n[gpt]\nmid=\"1\"\nmid=\"2\"",
    ] {
        fs::write(dir.join("models.toml"), invalid).unwrap();
        let mut response = body(&h.request("GET", models, &headers, b""));
        let warning = response.as_object_mut().unwrap().remove("warning").unwrap();
        assert!(warning.as_str().unwrap().contains("models.toml"));
        assert_eq!(response, fallback);
    }
    fs::write(
        dir.join("models.toml"),
        "\u{feff}# comment\r\n[claude]\nopus=\"large\"\nfable=\"custom\"\n[gpt]\nmid=\"balanced\"\nbatch=\"batch-v1[1m]\" # fast",
    )
    .unwrap();
    let registry = body(&h.request("GET", models, &headers, b""));
    assert_eq!(
        registry["gpt"],
        json!({"mid":"balanced","batch":"batch-v1[1m]"})
    );
    let path = h.dir.path().join("state/bridge/sessions/default.json");
    assert_eq!(
        body(&h.request("GET", route, &headers, b"")),
        json!({"main":{"model":"high","effort":"high","fast":false},"claude_slots":[],
            "gpt_slots":[{"model":"mid","effort":"high","trait":"auto","fast":false}],"mode":"general","workflow":"revision"})
    );
    assert!(!path.exists());
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut previous = json!({"marker":42, "mode":"arch","workflow":"crit",
        "main":{"model":"retired","effort":"low","fast":true,"extra":"keep"},
        "claude_slots":[{"model":"fable","effort":"low","trait":"auto"}],
        "gpt_slots":[{"model":"terra","effort":"high","fast":false,"trait":"auto","extra":{"keep":true}}]});
    fs::write(&path, previous.to_string()).unwrap();
    let mut slots = body(&h.request("GET", route, &headers, b""));
    assert_eq!(slots["main"]["model"], "retired");
    assert_eq!(slots["mode"], "general");
    assert_eq!(slots["workflow"], "revision");
    // Older clients may omit mode and workflow on slot edits.
    slots.as_object_mut().unwrap().remove("mode");
    slots.as_object_mut().unwrap().remove("workflow");
    assert_eq!(slots["claude_slots"][0]["model"], "fable");
    assert_eq!(slots["gpt_slots"][0]["model"], "mid");
    slots["gpt_slots"][0]["model"] = json!("batch");
    slots["main"]["model"] = json!("mid");
    slots["main"]["effort"] = json!("max");
    let bytes = serde_json::to_vec(&slots).unwrap();
    assert_status(
        &h.request("POST", route, &[("Cookie", &cookie)], &bytes),
        403,
    );
    assert_status(&h.request("POST", route, &headers, &bytes), 200);
    previous["gpt_slots"][0]["model"] = json!("batch");
    previous["main"]["model"] = json!("mid");
    previous["main"]["effort"] = json!("max");
    previous["mode"] = json!("general");
    previous["workflow"] = json!("revision");
    let saved = fs::read(&path).unwrap();
    assert_eq!(serde_json::from_slice::<Value>(&saved).unwrap(), previous);
    slots["gpt_slots"][0]["model"] = json!("missing");
    let response = h.request("POST", route, &headers, slots.to_string().as_bytes());
    assert_status(&response, 400);
    assert!(response.contains("Valid keys: batch, mid"));
    slots["gpt_slots"] = json!(vec![previous["gpt_slots"][0].clone(); 9]);
    assert_status(
        &h.request("POST", route, &headers, slots.to_string().as_bytes()),
        400,
    );
    assert_eq!(fs::read(path).unwrap(), saved);
}

#[test]
fn codex_session_panel_default_guard_applies_to_post_only() {
    let h = Harness::new();
    let dir = h.dir.path().join("state/bridge/sessions");
    fs::create_dir_all(&dir).unwrap();
    let cookie = h.login();
    let headers = post_headers(&cookie);
    for id in ["panel-default", "Panel-Default"] {
        let route = format!("/api/codex-sessions/{id}");
        let reply = h.request("POST", &route, &headers, br#"{"mode":"general"}"#);
        assert_status(&reply, 400);
        let error = body(&reply)["error"].as_str().unwrap().to_owned();
        assert!(error.contains("/api/sessions/default"), "{error}");
        // Reading is not blocked by the guard: a missing session is simply not found.
        let reply = h.request("GET", &route, &headers, b"");
        assert_status(&reply, 404);
    }
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
}

#[test]
fn codex_modes_use_harness_fields_and_preserve_other_session_data() {
    let h = Harness::new();
    let dir = h.dir.path().join("state/bridge/sessions");
    fs::create_dir_all(&dir).unwrap();
    let cookie = h.login();
    let headers = post_headers(&cookie);
    let original = json!({"main":{"model":"high","custom":true},"gpt":2,"mode":2,
        "workflow":"panel","research":{"profile":"test","stages":{"lit":[1]}},
        "study":{"profile":"math","exam":false,"stages":{"quiz":[2]}}, "air":{"extra":3}, "unknown":[4]});
    for (id, route) in [
        ("default", "/api/sessions/default"),
        ("session-01", "/api/codex-sessions/session-01"),
    ] {
        let path = dir.join(format!("{id}.json"));
        fs::write(&path, format!("\u{feff}{original}")).unwrap();
        assert_eq!(
            body(&h.request("GET", route, &headers, b""))["mode"],
            "general"
        );
        let edit = json!({"mode":"study","study":{"workflow":"quiz"}});
        assert_status(
            &h.request("POST", route, &headers, edit.to_string().as_bytes()),
            200,
        );
        let saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(
            saved,
            json!({"main":{"model":"high","custom":true},"gpt":2,"mode":2,"workflow":"revision","unknown":[4]})
        );
        let saved = fs::read(&path).unwrap();
        for edit in [
            json!({"mode":"other"}),
            json!({"mode":null}),
            json!({"mode":{"general":null}}),
            json!({"mode":"general","workflow":"unknown"}),
        ] {
            assert_status(
                &h.request("POST", route, &headers, edit.to_string().as_bytes()),
                400,
            );
        }
        assert_eq!(fs::read(&path).unwrap(), saved);
    }
    let mirror = body(&h.request("GET", "/api/sessions/session-01", &headers, b""));
    assert!(mirror["settings"]["main"].is_object());
    assert!(!h.dir.path().join("inbox/session-01.json").exists());
}

#[test]
fn codex_listing_uses_file_dates_and_only_existing_session_ids() {
    let h = Harness::new();
    let cookie = h.login();
    let headers = post_headers(&cookie);
    let dir = h.dir.path().join("state/bridge/sessions");
    fs::create_dir_all(&dir).unwrap();
    let now = SystemTime::now();
    for (file, age) in [
        ("codex-01.json", 80),
        ("codex-02.json", 60),
        ("default.json", 5),
        ("short.json", 1),
        ("codex-03.lock", 2),
    ] {
        let f = File::create(dir.join(file)).unwrap();
        f.set_times(FileTimes::new().set_modified(now - Duration::from_secs(age)))
            .unwrap();
    }
    fs::create_dir(dir.join("codex-dir.json")).unwrap();
    let rows = body(&h.request("GET", "/api/sessions", &headers, b""));
    let ids: Vec<_> = rows
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["codex"] == true)
        .map(|row| row["session_id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["codex-02", "codex-01"]);
    let route = "/api/codex-sessions/missing-01";
    assert_status(
        &h.request("POST", route, &headers, br#"{"mode":"general"}"#),
        404,
    );
    assert!(!dir.join("missing-01.json").exists());
    assert_status(
        &h.request("GET", "/api/codex-sessions/../default", &headers, b""),
        400,
    );
}

#[test]
fn panel_default_session_cannot_be_written_and_points_to_default_template() {
    let h = Harness::new();
    // Seed panel state so that, without the guard, these POSTs would be accepted.
    for id in ["panel-default", "panel-default-2"] {
        state(h.dir.path(), id, Duration::ZERO);
    }
    let seeded = h.dir.path().join("state/panel-default.json");
    let before = fs::read(&seeded).unwrap();
    let cookie = h.login();
    let headers = post_headers(&cookie);
    let settings = serde_json::to_vec(&good()).unwrap();
    for id in ["panel-default", "Panel-Default"] {
        let reply = h.request("POST", &format!("/api/sessions/{id}"), &headers, &settings);
        assert_status(&reply, 400);
        let error = body(&reply)["error"].as_str().unwrap().to_owned();
        assert!(error.contains("/api/sessions/default"), "{error}");
    }
    let sessions = h.dir.path().join("state/bridge/sessions");
    let written: Vec<_> = fs::read_dir(&sessions)
        .into_iter()
        .flatten()
        .map(|e| e.unwrap().file_name())
        .filter(|n| {
            n.to_string_lossy()
                .to_lowercase()
                .starts_with("panel-default")
        })
        .collect();
    assert!(written.is_empty(), "{written:?}");
    assert_eq!(fs::read(&seeded).unwrap(), before);
    // An ordinary id with the same prefix is still accepted.
    assert_status(
        &h.request("POST", "/api/sessions/panel-default-2", &headers, &settings),
        200,
    );
}
