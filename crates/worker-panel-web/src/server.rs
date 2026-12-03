use crate::{
    appindex::AppIndex,
    auth::{self, Auth, RATE_WINDOW},
    config::Config,
    settings::{Settings, valid_open_session, valid_session_id},
    store::{MAX_BODY, RECENT, Store},
    timestamp,
};
use axum::{
    Router,
    body::{Body, Bytes},
    extract::{ConnectInfo, DefaultBodyLimit, FromRequest, Request, State},
    http::{HeaderMap, HeaderValue, Method, Response, Uri},
    serve::{IncomingStream, Listener},
};
use serde::Serialize;
use std::{
    collections::HashMap,
    fs::{self, OpenOptions},
    future::Future,
    io::{self, Write},
    net::{IpAddr, SocketAddr},
    path::{Path, PathBuf},
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll},
    time::{Duration, Instant, SystemTime},
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::{TcpListener, TcpStream},
};

pub const LOG_CAP: u64 = 1024 * 1024;
pub const BODY_DEADLINE: Duration = Duration::from_secs(10);
pub const HEAD_DEADLINE: Duration = Duration::from_secs(10);
pub const MAX_CONNECTIONS: usize = 32;
pub const MAX_PER_IP: usize = 4;
const MAX_PRE_LINE_PER_IP: usize = 8;
const SESSION_RESERVE: usize = 4;

#[derive(Default)]
struct LogState {
    limited: HashMap<IpAddr, Instant>,
}
#[derive(Clone)]
pub struct Logger {
    path: PathBuf,
    state: Arc<Mutex<LogState>>,
}
impl Logger {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            state: Arc::new(Mutex::new(LogState::default())),
        }
    }
    pub fn event(&self, event: &str) -> io::Result<()> {
        let _lock = self.state.lock().unwrap_or_else(|e| e.into_inner());
        self.append(event)
    }
    pub fn rate_limited(&self, ip: IpAddr, now: Instant) -> io::Result<()> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state
            .limited
            .retain(|_, last| now.saturating_duration_since(*last) < RATE_WINDOW);
        if state.limited.contains_key(&ip) {
            return Ok(());
        }
        self.append(&format!("rate_limited ip={ip}"))?;
        state.limited.insert(ip, now);
        Ok(())
    }
    fn append(&self, event: &str) -> io::Result<()> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        let line = format!("{} {}\n", timestamp(), event.replace(['\r', '\n'], " "));
        if line.len() as u64 > LOG_CAP {
            return Err(io::Error::other("log entry exceeds size cap"));
        }
        let size = match fs::metadata(&self.path) {
            Ok(meta) => meta.len(),
            Err(e) if e.kind() == io::ErrorKind::NotFound => 0,
            Err(e) => return Err(e),
        };
        if size + line.len() as u64 > LOG_CAP {
            let mut archive = self.path.as_os_str().to_owned();
            archive.push(".1");
            // Atomic replacement of the previous archive; never truncate the active log first.
            if let Err(error) = Self::rotate(&self.path, Path::new(&archive)) {
                let mut fallback = self.path.as_os_str().to_owned();
                fallback.push(".fallback");
                let fallback = Path::new(&fallback);
                let warning = format!("{} log rotation failed ({:?})\n", timestamp(), error.kind());
                let length = (warning.len() + line.len()) as u64;
                if length > LOG_CAP {
                    return Err(io::Error::other("fallback entry exceeds size cap"));
                }
                match fs::metadata(fallback) {
                    Ok(meta) if meta.len().saturating_add(length) > LOG_CAP => {
                        let mut archive = fallback.as_os_str().to_owned();
                        archive.push(".1");
                        Self::rotate(fallback, Path::new(&archive))?;
                    }
                    Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                    _ => {}
                }
                let mut file = OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(fallback)?;
                file.write_all(warning.as_bytes())?;
                return file.write_all(line.as_bytes());
            }
        }
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?
            .write_all(line.as_bytes())
    }

    fn rotate(source: &Path, archive: &Path) -> io::Result<()> {
        #[cfg(windows)]
        for delay in [20, 40, 80] {
            match fs::rename(source, archive) {
                Err(e) if matches!(e.raw_os_error(), Some(32 | 33 | 170)) => {
                    std::thread::sleep(Duration::from_millis(delay));
                }
                result => return result,
            }
        }
        fs::rename(source, archive)
    }
}

#[derive(Default)]
struct Counts {
    total: usize,
    peers: HashMap<IpAddr, usize>,
    pre_line: HashMap<IpAddr, usize>,
}
struct Permit {
    counts: Arc<Mutex<Counts>>,
    ip: IpAddr,
    counted_peer: bool,
    pre_line: bool,
}
impl Permit {
    fn acquire(counts: &Arc<Mutex<Counts>>, ip: IpAddr, auth: &Mutex<Auth>) -> Option<Self> {
        let mut state = counts.lock().unwrap_or_else(|e| e.into_inner());
        if state.total >= MAX_CONNECTIONS
            || (state.total >= MAX_CONNECTIONS - SESSION_RESERVE
                && !auth
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .has_session(ip, Instant::now()))
        {
            return None;
        }
        state.total += 1;
        Some(Self {
            counts: counts.clone(),
            ip,
            counted_peer: false,
            pre_line: false,
        })
    }

    fn acquire_socket(counts: &Arc<Mutex<Counts>>, ip: IpAddr, auth: &Mutex<Auth>) -> Option<Self> {
        let mut permit = Self::acquire(counts, ip, auth)?;
        {
            let mut state = counts.lock().unwrap_or_else(|e| e.into_inner());
            let count = state.pre_line.entry(ip).or_default();
            if *count >= MAX_PRE_LINE_PER_IP {
                return None;
            }
            *count += 1;
            permit.pre_line = true;
        }
        Some(permit)
    }

    fn count_peer(&mut self) -> bool {
        let mut state = self.counts.lock().unwrap_or_else(|e| e.into_inner());
        let count = state.peers.entry(self.ip).or_default();
        if *count >= MAX_PER_IP {
            return false;
        }
        *count += 1;
        self.counted_peer = true;
        if self.pre_line {
            release_peer(&mut state.pre_line, self.ip);
            self.pre_line = false;
        }
        true
    }
}
impl Drop for Permit {
    fn drop(&mut self) {
        let mut state = self.counts.lock().unwrap_or_else(|e| e.into_inner());
        state.total -= 1;
        if self.counted_peer {
            release_peer(&mut state.peers, self.ip);
        }
        if self.pre_line {
            release_peer(&mut state.pre_line, self.ip);
        }
    }
}

fn release_peer(peers: &mut HashMap<IpAddr, usize>, ip: IpAddr) {
    let count = peers.get_mut(&ip).expect("permit owns a peer slot");
    *count -= 1;
    if *count == 0 {
        peers.remove(&ip);
    }
}

// The socket can be replaced without rebuilding the router, sessions or permits.
trait ListeningSocket: Sized + Send {
    fn bind(addr: SocketAddr) -> impl Future<Output = io::Result<Self>> + Send;
    fn accept_peer(&self) -> impl Future<Output = io::Result<(TcpStream, SocketAddr)>> + Send;
}

impl ListeningSocket for TcpListener {
    async fn bind(addr: SocketAddr) -> io::Result<Self> {
        TcpListener::bind(addr).await
    }
    async fn accept_peer(&self) -> io::Result<(TcpStream, SocketAddr)> {
        self.accept().await
    }
}

async fn bind_with_retry<S: ListeningSocket>(addr: SocketAddr, logger: &Logger) -> S {
    let mut delay = Duration::from_secs(1);
    loop {
        match S::bind(addr).await {
            Ok(socket) => return socket,
            Err(error) => {
                let _ = logger.event(&format!(
                    "bind {addr} failed: {error}; retry in {}s",
                    delay.as_secs()
                ));
                tokio::time::sleep(delay).await;
                delay = (delay * 2).min(Duration::from_secs(30));
            }
        }
    }
}

// Admission is before HTTP parsing, so incomplete headers also consume a bounded slot.
struct LimitedListener<S = TcpListener> {
    listener: Option<S>,
    addr: SocketAddr,
    logger: Logger,
    counts: Arc<Mutex<Counts>>,
    auth: Arc<Mutex<Auth>>,
}
struct LimitedStream {
    stream: TcpStream,
    permit: Permit,
    line_started: bool,
    head_complete: Arc<AtomicBool>,
    head_deadline: Pin<Box<tokio::time::Sleep>>,
    deadline: Pin<Box<tokio::time::Sleep>>,
}
impl LimitedStream {
    fn check_io_deadline(&mut self, cx: &mut Context<'_>) -> io::Result<()> {
        if self.deadline.as_mut().poll(cx).is_ready() {
            Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "connection deadline exceeded",
            ))
        } else {
            Ok(())
        }
    }
}
impl AsyncRead for LimitedStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        self.check_io_deadline(cx)?;
        if !self.head_complete.load(Ordering::Relaxed)
            && self.head_deadline.as_mut().poll(cx).is_ready()
        {
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "request head deadline exceeded",
            )));
        }
        let start = buf.filled().len();
        std::task::ready!(Pin::new(&mut self.stream).poll_read(cx, buf))?;
        if !self.permit.counted_peer {
            for &byte in &buf.filled()[start..] {
                match byte {
                    b'\n' if self.line_started => {
                        if !self.permit.count_peer() {
                            buf.set_filled(start);
                            return Poll::Ready(Err(io::Error::other(
                                "peer connection limit reached",
                            )));
                        }
                        break;
                    }
                    b'\r' | b'\n' => {}
                    _ => self.line_started = true,
                }
            }
        }
        Poll::Ready(Ok(()))
    }
}
impl AsyncWrite for LimitedStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.check_io_deadline(cx)?;
        Pin::new(&mut self.stream).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.check_io_deadline(cx)?;
        Pin::new(&mut self.stream).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.check_io_deadline(cx)?;
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}
impl<S: ListeningSocket + 'static> Listener for LimitedListener<S> {
    type Io = LimitedStream;
    type Addr = SocketAddr;
    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        let mut errors = 0;
        loop {
            if self.listener.is_none() {
                self.listener = Some(bind_with_retry(self.addr, &self.logger).await);
                let _ = self
                    .logger
                    .event(&format!("rebound listener {}", self.addr));
            }
            match self.listener.as_ref().unwrap().accept_peer().await {
                Ok((stream, addr)) => {
                    errors = 0;
                    if let Some(permit) =
                        Permit::acquire_socket(&self.counts, addr.ip(), &self.auth)
                    {
                        return (
                            LimitedStream {
                                stream,
                                permit,
                                line_started: false,
                                head_complete: Arc::new(AtomicBool::new(false)),
                                head_deadline: Box::pin(tokio::time::sleep(HEAD_DEADLINE)),
                                deadline: Box::pin(tokio::time::sleep(Duration::from_secs(30))),
                            },
                            addr,
                        );
                    }
                    // Best-effort, nonblocking refusal: never wait on a rejected client.
                    let _ = stream.try_write(b"HTTP/1.1 429 Too Many Requests\r\nConnection: close\r\nContent-Length: 0\r\nRetry-After: 10\r\n\r\n");
                }
                Err(error) => {
                    errors += 1;
                    if errors == 5 {
                        self.listener = None;
                        let _ = self.logger.event(&format!(
                            "five consecutive accept failures on {}: {error}; rebinding",
                            self.addr
                        ));
                        errors = 0;
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    } else {
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                }
            }
        }
    }
    fn local_addr(&self) -> io::Result<SocketAddr> {
        Ok(self.addr)
    }
}
#[derive(Clone)]
struct Peer(SocketAddr, Arc<AtomicBool>);
impl axum::extract::connect_info::Connected<IncomingStream<'_, LimitedListener>> for Peer {
    fn connect_info(stream: IncomingStream<'_, LimitedListener>) -> Self {
        Self(*stream.remote_addr(), stream.io().head_complete.clone())
    }
}

struct Reply {
    code: u16,
    body: String,
    kind: &'static str,
    extra: Vec<(&'static str, String)>,
}
impl Reply {
    fn json(code: u16, value: impl Serialize) -> Self {
        Self {
            code,
            body: serde_json::to_string(&value).expect("response JSON is serializable"),
            kind: "application/json; charset=utf-8",
            extra: vec![],
        }
    }
    fn error(code: u16, message: &str) -> Self {
        Self::json(code, serde_json::json!({"error": message}))
    }
    fn html(body: &str) -> Self {
        Self {
            code: 200,
            body: body.into(),
            kind: "text/html; charset=utf-8",
            extra: vec![],
        }
    }
    fn redirect(location: &str) -> Self {
        Self {
            code: 303,
            body: String::new(),
            kind: "text/plain; charset=utf-8",
            extra: vec![("Location", location.into())],
        }
    }
}

impl Reply {
    fn response(self) -> Response<Body> {
        let mut builder = Response::builder().status(self.code);
        for (name, value) in [
            ("Content-Type", self.kind),
            ("Cache-Control", "no-store"),
            ("Connection", "close"),
            ("X-Content-Type-Options", "nosniff"),
            // Not no-referrer: under that policy browsers send `Origin: null` on the login form POST,
            // which the exact Origin check rejects. same-origin still sends nothing cross-site.
            ("Referrer-Policy", "same-origin"),
            ("X-Frame-Options", "DENY"),
            (
                "Content-Security-Policy",
                "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'",
            ),
        ] {
            builder = builder.header(name, value);
        }
        for (name, value) in self.extra {
            builder = builder.header(name, value);
        }
        builder
            .body(Body::from(self.body))
            .expect("static response headers are valid")
    }
}

pub struct App {
    store: Store,
    home: PathBuf,
    app_index: AppIndex,
    usage: crate::usage::UsageCache,
    auth: Arc<Mutex<Auth>>,
    redemption: Mutex<()>,
    token: String,
    logger: Logger,
    authority: String,
    extra_hosts: Vec<String>,
    requests: Arc<Mutex<Counts>>,
}
impl App {
    pub fn new(config: &Config, token: String, log_path: PathBuf) -> Self {
        Self::with_usage_roots(
            config,
            token,
            log_path,
            crate::usage::UsageRoots::from_env(),
        )
    }
    pub fn with_usage_roots(
        config: &Config,
        token: String,
        log_path: PathBuf,
        roots: crate::usage::UsageRoots,
    ) -> Self {
        Self {
            store: Store::with_home(config.state_dir.clone(), config.home.clone()),
            home: config.home.clone(),
            app_index: AppIndex::new(config.home.join("state/panel/app-index")),
            usage: crate::usage::UsageCache::new(roots),
            auth: Arc::new(Mutex::new(Auth::default())),
            redemption: Mutex::new(()),
            token,
            logger: Logger::new(log_path),
            authority: String::new(),
            extra_hosts: config
                .extra_hosts
                .iter()
                .filter(|host| crate::config::valid_host(host))
                .cloned()
                .collect(),
            requests: Arc::new(Mutex::new(Counts::default())),
        }
    }
    pub async fn serve(self, listener: TcpListener) -> io::Result<()> {
        self.serve_until(listener, std::future::pending()).await
    }
    pub async fn bind_and_serve(self, config: &Config) -> io::Result<()> {
        let listener = bind_with_retry(config.address()?, &self.logger).await;
        self.serve(listener).await
    }
    pub async fn serve_until(
        mut self,
        listener: TcpListener,
        shutdown: impl Future<Output = ()> + Send + 'static,
    ) -> io::Result<()> {
        // Use the actual socket address, including an ephemeral port chosen by the OS.
        let addr = listener.local_addr()?;
        self.authority = addr.to_string();
        self.logger
            .event(&format!("startup bind={}", self.authority))?;
        let auth = self.auth.clone();
        let logger = self.logger.clone();
        let router = Router::new()
            .fallback(dispatch)
            .layer(DefaultBodyLimit::max(MAX_BODY))
            .with_state(Arc::new(self));
        let listener = LimitedListener {
            listener: Some(listener),
            addr,
            logger,
            auth,
            counts: Arc::new(Mutex::new(Counts::default())),
        };
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<Peer>(),
        )
        .with_graceful_shutdown(shutdown)
        .await
    }
    fn route(&self, request: OwnedRequest) -> Reply {
        let OwnedRequest {
            uri,
            method,
            headers,
            bytes,
            ip,
        } = request;
        let path = uri.path();
        let now = Instant::now();
        if path == "/open" && method == Method::GET {
            if headers.contains_key("sec-fetch-site")
                && header(&headers, "Sec-Fetch-Site") != Some("none")
            {
                return Reply::error(403, "open requires direct navigation");
            }
            let (ticket, session) = match open_query(uri.query().unwrap_or("")) {
                Ok(params) => params,
                Err(reply) => return reply,
            };
            let redeemed = {
                let _guard = self.redemption.lock().unwrap_or_else(|e| e.into_inner());
                crate::ticket::consume(&self.home, &ticket)
            };
            return match redeemed {
                Ok(true) => {
                    self.start_session(ip, now, session.as_deref(), crate::ticket::SESSION_TTL)
                }
                Ok(false) => Reply::error(401, "invalid token"),
                Err(e) => {
                    let _ = self
                        .logger
                        .event(&format!("ticket consume error ip={ip}: {e}"));
                    if e.kind() == io::ErrorKind::WouldBlock {
                        let mut reply = Reply::error(503, "ticket is busy; retry shortly");
                        reply.extra.push(("Retry-After", "1".into()));
                        reply
                    } else {
                        Reply::error(401, "invalid token")
                    }
                }
            };
        }
        if path == "/login" && method == Method::GET {
            let mut reply = Reply::html(LOGIN_PAGE);
            reply.extra.push(("X-Worker-Panel", "1".into()));
            return reply;
        }
        if path == "/login" && method == Method::POST {
            return self.login(&headers, &bytes, ip, now);
        }
        let cookie = header(&headers, "Cookie");
        {
            let mut auth = self.auth.lock().unwrap_or_else(|e| e.into_inner());
            if !auth.valid(cookie, now) {
                return if path == "/api" || path.starts_with("/api/") || path == "/logout" {
                    Reply::error(401, "login required")
                } else {
                    Reply::redirect("/login")
                };
            }
            if method == Method::POST
                && !auth::csrf_valid(header(&headers, "X-WPW"), header(&headers, "Content-Type"))
            {
                return Reply::error(
                    403,
                    "POST requires X-WPW: 1 and Content-Type: application/json",
                );
            }
            if path == "/logout" && method == Method::POST {
                if !serde_json::from_slice::<serde_json::Value>(&bytes).is_ok_and(|v| v.is_object())
                {
                    return Reply::error(400, "logout requires a JSON object");
                }
                auth.revoke(cookie.unwrap_or(""));
                let mut reply = Reply::json(200, serde_json::json!({"logged_out": true}));
                reply.extra.push((
                    "Set-Cookie",
                    "wpw_session=; HttpOnly; SameSite=Strict; Path=/; Max-Age=0".into(),
                ));
                return reply;
            }
        }
        if path == "/" && method == Method::GET {
            return Reply::html(include_str!("page.html"));
        }
        if path == "/api/usage" && method == Method::GET {
            return Reply::json(200, &*self.usage.get());
        }
        if path == "/api/models" && method == Method::GET {
            return Reply::json(200, crate::models::Models::load(&self.home));
        }
        let codex_id = if path == "/api/sessions/default" {
            Some("default")
        } else if let Some(id) = path.strip_prefix("/api/codex-sessions/") {
            if !valid_session_id(id) {
                return Reply::error(400, "invalid Codex session id");
            }
            // As for /api/sessions/: reading is harmless, a write would be ignored.
            if method == Method::POST && id.eq_ignore_ascii_case("panel-default") {
                return Reply::error(
                    400,
                    "session panel-default always uses the default template; edit /api/sessions/default instead",
                );
            }
            Some(id)
        } else {
            None
        };
        if let Some(id) = codex_id {
            let models = crate::models::Models::load(&self.home);
            let result = match method {
                Method::GET => crate::template::load(&self.home, id, &models),
                Method::POST => crate::template::save(&self.home, id, &bytes, &models),
                _ => return Reply::error(405, "method not allowed"),
            };
            return match result {
                Ok(slots) => Reply::json(200, slots),
                Err(e) if e.kind() == io::ErrorKind::InvalidData => {
                    Reply::error(400, &e.to_string())
                }
                Err(e) => storage_error(e),
            };
        }
        if path == "/api/presets/models" {
            if method != Method::POST {
                return Reply::error(405, "method not allowed");
            }
            return match crate::presets::update(&self.home, &bytes) {
                Ok(value) => Reply::json(200, value),
                Err(e) if e.kind() == io::ErrorKind::InvalidData => {
                    Reply::error(400, &e.to_string())
                }
                Err(e) if e.kind() == io::ErrorKind::ResourceBusy => {
                    Reply::error(409, &e.to_string())
                }
                Err(e) => Reply::error(500, &format!("프리셋 수정값을 저장하지 못했습니다. ({e})")),
            };
        }
        if path == "/api/presets" {
            return match method {
                Method::GET => match crate::presets::list(&self.home) {
                    Ok(list) => Reply::json(200, list),
                    Err(e) if e.kind() == io::ErrorKind::InvalidData => {
                        Reply::error(400, &e.to_string())
                    }
                    Err(_) => Reply::error(500, "Could not read installed presets"),
                },
                Method::POST => match serde_json::from_slice::<crate::presets::Selection>(&bytes) {
                    Ok(selection)
                        if bytes.iter().copied().find(|b| !b.is_ascii_whitespace())
                            == Some(b'{') =>
                    {
                        match selection.apply(&self.home) {
                            Ok(value) => Reply::json(200, value),
                            Err(e) => Reply::error(400, &e.to_string()),
                        }
                    }
                    _ => Reply::error(400, "Expected a preset name"),
                },
                _ => Reply::error(405, "method not allowed"),
            };
        }
        if path == "/api/sessions" && method == Method::GET {
            let now = SystemTime::now();
            let app = self.app_index.recent(now, RECENT);
            return match self.store.list_sessions(Some(&app), now, |name| {
                let _ = self
                    .logger
                    .event(&format!("session list skipped file={name}"));
            }) {
                Ok(rows) => Reply::json(200, rows),
                Err(_) => Reply::error(500, "could not read session directory"),
            };
        }
        if let Some(id) = path.strip_prefix("/api/sessions/") {
            if !valid_session_id(id) {
                return Reply::error(400, "session_id must match [A-Za-z0-9-]{8,64}");
            }
            // The bridge reads panel-default live from the default template; a
            // panel-default.json written here would be ignored and misleading.
            if method == Method::POST && id.eq_ignore_ascii_case("panel-default") {
                return Reply::error(
                    400,
                    "session panel-default always uses the default template; edit the default session (/api/sessions/default) instead",
                );
            }
            if method == Method::GET {
                return match self.store.detail(id) {
                    Ok(detail) => Reply::json(200, detail),
                    Err(e) => storage_error(e),
                };
            }
            if method == Method::POST {
                let settings =
                    match Settings::parse_with(&bytes, &crate::models::Models::load(&self.home)) {
                        Ok(settings) => settings,
                        Err(e) => return Reply::error(400, &format!("invalid SETTINGS: {e}")),
                    };
                return match self.store.write(id, settings) {
                    Ok(nonce) => {
                        if self
                            .logger
                            .event(&format!("settings_write session_id={id} nonce={nonce}"))
                            .is_err()
                        {
                            return Reply::error(
                                500,
                                "settings queued but audit log failed; refresh session status before retrying",
                            );
                        }
                        Reply::json(200, serde_json::json!({"nonce": nonce}))
                    }
                    Err(e)
                        if e.get_ref()
                            .is_some_and(|cause| cause.is::<crate::store::Superseded>()) =>
                    {
                        Reply::json(409, serde_json::json!({"superseded": true}))
                    }
                    Err(e) => storage_error(e),
                };
            }
            return Reply::error(405, "method not allowed");
        }
        Reply::error(404, "route not found")
    }
    fn login(&self, headers: &HeaderMap, bytes: &[u8], ip: IpAddr, now: Instant) -> Reply {
        // The entire check/update transaction is serialized; no network read holds this mutex.
        let mut auth = self.auth.lock().unwrap_or_else(|e| e.into_inner());
        if auth.limited(ip, now) {
            drop(auth);
            let _ = self.logger.rate_limited(ip, now);
            let mut reply = Reply::error(429, "too many failed logins; wait 10 minutes");
            reply.extra.push(("Retry-After", "600".into()));
            return reply;
        }
        if !header(headers, "Content-Type").is_some_and(|v| {
            v.split(';')
                .next()
                .unwrap_or("")
                .trim()
                .eq_ignore_ascii_case("application/x-www-form-urlencoded")
        }) {
            return Reply::error(415, "login requires application/x-www-form-urlencoded");
        }
        let verified = form_token(bytes)
            .as_deref()
            .is_some_and(|value| auth::token_matches(&self.token, value));
        if !verified {
            auth.failed(ip, now);
            drop(auth);
            if self.logger.event(&format!("login fail ip={ip}")).is_err() {
                return Reply::error(500, "audit log unavailable");
            }
            return Reply::error(401, "invalid token");
        }
        drop(auth);
        self.start_session(ip, now, None, auth::SESSION_TTL)
    }

    fn start_session(
        &self,
        ip: IpAddr,
        now: Instant,
        session: Option<&str>,
        ttl: Duration,
    ) -> Reply {
        if self
            .logger
            .event(&format!("login success ip={ip}"))
            .is_err()
        {
            return Reply::error(500, "audit log unavailable");
        }
        match self
            .auth
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .issue_for_peer(Some(ip), now, ttl)
        {
            Ok(id) => {
                let mut reply = match session {
                    Some(id) => Reply::redirect(&format!("/#session={id}")),
                    None => Reply::redirect("/"),
                };
                reply
                    .extra
                    .push(("Set-Cookie", auth::session_cookie_for(&id, ttl)));
                reply
            }
            Err(_) => Reply::error(500, "session creation failed"),
        }
    }
}
struct OwnedRequest {
    uri: Uri,
    method: Method,
    headers: HeaderMap,
    bytes: Bytes,
    ip: IpAddr,
}
async fn dispatch(
    State(app): State<Arc<App>>,
    ConnectInfo(Peer(peer, head_complete)): ConnectInfo<Peer>,
    request: Request,
) -> Response<Body> {
    head_complete.store(true, Ordering::Relaxed);
    let ticket_route = request.uri().path() == "/open";
    let mut response = dispatch_request(app, peer, request).await;
    if ticket_route {
        response
            .headers_mut()
            .insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    }
    response
}
async fn dispatch_request(app: Arc<App>, peer: SocketAddr, request: Request) -> Response<Body> {
    let Some(mut permit) = Permit::acquire(&app.requests, peer.ip(), &app.auth) else {
        return Reply::error(429, "concurrent request limit reached").response();
    };
    if !permit.count_peer() {
        return Reply::error(429, "concurrent request limit reached").response();
    }
    if let Err(reply) = check_authority(
        request.headers(),
        request.method(),
        &app.authority,
        &app.extra_hosts,
    ) {
        return reply.response();
    }
    if header(request.headers(), "Content-Length")
        .and_then(|v| v.parse::<usize>().ok())
        .is_some_and(|length| length > MAX_BODY)
    {
        return Reply::error(413, "request body exceeds 64 KiB").response();
    }
    let uri = request.uri().clone();
    let method = request.method().clone();
    let headers = request.headers().clone();
    let bytes = match tokio::time::timeout(BODY_DEADLINE, Bytes::from_request(request, &())).await {
        Err(_) => return Reply::error(408, "request body deadline exceeded").response(),
        Ok(Err(error)) => {
            return Reply::error(
                error.status().as_u16(),
                "invalid request body or body exceeds 64 KiB",
            )
            .response();
        }
        Ok(Ok(bytes)) => bytes,
    };
    // The permit is owned by the blocking job even if the client disconnects.
    match tokio::task::spawn_blocking(move || {
        let _permit = permit;
        app.route(OwnedRequest {
            uri,
            method,
            headers,
            bytes,
            ip: peer.ip(),
        })
    })
    .await
    {
        Ok(reply) => reply.response(),
        Err(_) => Reply::error(500, "request processing failed").response(),
    }
}
fn check_authority(
    headers: &HeaderMap,
    method: &Method,
    bound: &str,
    extra_hosts: &[String],
) -> Result<(), Reply> {
    let host = header(headers, "Host")
        .filter(|host| *host == bound || extra_hosts.iter().any(|alias| alias == host));
    let Some(host) = host else {
        return Err(Reply::error(
            421,
            "Host must exactly match a configured address",
        ));
    };
    if method == Method::POST
        && headers.contains_key("origin")
        && header(headers, "Origin") != Some(format!("http://{host}").as_str())
    {
        return Err(Reply::error(403, "Origin must match this server"));
    }
    Ok(())
}
fn storage_error(error: io::Error) -> Reply {
    if error.kind() == io::ErrorKind::NotFound {
        Reply::error(404, "known session not found")
    } else {
        Reply::error(500, "session storage unavailable or invalid")
    }
}
fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let mut values = headers.get_all(name).iter();
    let value = values.next()?.to_str().ok()?;
    values.next().is_none().then_some(value)
}

fn decode(value: &str) -> Option<String> {
    let mut out = Vec::new();
    let mut bytes = value.bytes();
    while let Some(byte) = bytes.next() {
        match byte {
            b'+' => out.push(b' '),
            b'%' => {
                let a = char::from(bytes.next()?).to_digit(16)?;
                let b = char::from(bytes.next()?).to_digit(16)?;
                out.push((a * 16 + b) as u8);
            }
            b => out.push(b),
        }
    }
    String::from_utf8(out).ok()
}

fn open_query(query: &str) -> Result<(String, Option<String>), Reply> {
    let invalid_ticket = || Reply::error(401, "invalid token");
    let invalid_session = || Reply::error(400, "invalid session id");
    let mut ticket = None;
    let mut session = None;
    for param in query.split('&') {
        let (key, value) = param.split_once('=').unwrap_or((param, ""));
        match decode(key).as_deref() {
            Some("ticket") if ticket.is_none() => {
                ticket = Some(decode(value).ok_or_else(invalid_ticket)?)
            }
            Some("session") => {
                let id = decode(value)
                    .filter(|id| valid_open_session(id))
                    .ok_or_else(invalid_session)?;
                if session.replace(id).is_some() {
                    return Err(invalid_session());
                }
            }
            _ => return Err(invalid_ticket()),
        }
    }
    Ok((ticket.ok_or_else(invalid_ticket)?, session))
}

fn form_token(bytes: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(bytes).ok()?;
    let mut parts = text.split('&');
    let (key, value) = parts.next()?.split_once('=')?;
    if parts.next().is_some() || decode(key)? != "token" {
        return None;
    }
    decode(value)
}

const LOGIN_PAGE: &str = r#"<!doctype html><html lang="ko"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>워커 패널 로그인</title><style>body{font:16px system-ui,sans-serif;background:#f5f5f5;color:#171717;margin:10vh auto;padding:24px;max-width:420px}form{display:grid;gap:16px;background:white;border:1px solid #aaa;padding:24px;border-radius:12px}input,button{font:inherit;padding:12px;border:1px solid #777;border-radius:6px}button{background:#171717;color:white}form,input,button{min-width:0;box-sizing:border-box}@media(prefers-color-scheme:dark){:root{color-scheme:dark}body{background:#181a1e;color:#f0f0f0}form{background:#22252a;border-color:#858e9b}input{background:#2b2e34;color:#f0f0f0}button{background:#f0f0f0;color:#22252a}}</style></head><body><h1>워커 패널</h1><form method="post" action="/login"><label for="token">접속 토큰</label><input id="token" name="token" type="password" autocomplete="current-password" required maxlength="64"><button type="submit">로그인</button></form></body></html>"#;

#[cfg(test)]
mod limit_tests {
    use super::*;
    #[test]
    fn accept_errors_drop_socket_and_retry_failed_rebind() {
        use std::sync::atomic::AtomicUsize;
        static BINDS: AtomicUsize = AtomicUsize::new(0);
        static FAILURES: AtomicUsize = AtomicUsize::new(0);
        struct Socket {
            inner: TcpListener,
            broken: bool,
        }
        impl ListeningSocket for Socket {
            async fn bind(addr: SocketAddr) -> io::Result<Self> {
                if BINDS.fetch_add(1, Ordering::Relaxed) == 0 {
                    return Err(io::ErrorKind::AddrNotAvailable.into());
                }
                Ok(Self {
                    inner: TcpListener::bind(addr).await?,
                    broken: false,
                })
            }
            async fn accept_peer(&self) -> io::Result<(TcpStream, SocketAddr)> {
                if self.broken {
                    FAILURES.fetch_add(1, Ordering::Relaxed);
                    return Err(io::ErrorKind::NetworkDown.into());
                }
                let _client = TcpStream::connect(self.inner.local_addr()?).await?;
                self.inner.accept().await
            }
        }
        let dir = tempfile::tempdir().unwrap();
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let inner = TcpListener::bind("127.0.0.1:0").await.unwrap();
                let addr = inner.local_addr().unwrap();
                let mut listener = LimitedListener {
                    addr,
                    listener: Some(Socket {
                        inner,
                        broken: true,
                    }),
                    counts: Arc::default(),
                    auth: Arc::default(),
                    logger: Logger::new(dir.path().join("log")),
                };
                let (stream, _) = tokio::time::timeout(Duration::from_secs(6), listener.accept())
                    .await
                    .unwrap();
                assert_eq!(stream.stream.local_addr().unwrap(), addr);
                assert_eq!(FAILURES.load(Ordering::Relaxed), 5);
                assert_eq!(BINDS.load(Ordering::Relaxed), 2);
                let log = fs::read_to_string(dir.path().join("log")).unwrap();
                assert!(
                    log.contains("five consecutive accept failures") && log.contains("retry in 1s")
                );
            });
    }

    #[test]
    fn expired_connection_refuses_write_flush_and_shutdown() {
        use tokio::io::AsyncWriteExt;
        let dir = tempfile::tempdir().unwrap();
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
                let _peer = TcpStream::connect(listener.local_addr().unwrap())
                    .await
                    .unwrap();
                let mut listener = LimitedListener {
                    addr: listener.local_addr().unwrap(),
                    listener: Some(listener),
                    logger: Logger::new(dir.path().join("log")),
                    counts: Arc::default(),
                    auth: Arc::default(),
                };
                let (mut stream, _) = listener.accept().await;
                stream.write_all(b"ok").await.unwrap();
                stream.deadline.as_mut().reset(tokio::time::Instant::now());
                stream.deadline.as_mut().await;
                assert_eq!(
                    stream.write(b"x").await.unwrap_err().kind(),
                    io::ErrorKind::TimedOut
                );
                assert_eq!(
                    stream.flush().await.unwrap_err().kind(),
                    io::ErrorKind::TimedOut
                );
                assert_eq!(
                    stream.shutdown().await.unwrap_err().kind(),
                    io::ErrorKind::TimedOut
                );
            });
    }
    #[test]
    fn reserved_slots_require_a_live_session_for_the_peer() {
        let counts = Arc::new(Mutex::new(Counts::default()));
        let auth = Mutex::new(Auth::default());
        let guest = IpAddr::from([127, 0, 0, 1]);
        let member = IpAddr::from([127, 0, 0, 2]);
        let mut guards = Vec::new();
        for _ in 0..MAX_CONNECTIONS - SESSION_RESERVE {
            guards.push(Permit::acquire(&counts, guest, &auth).unwrap());
        }
        let now = Instant::now();
        let id = auth
            .lock()
            .unwrap()
            .issue_for_peer(Some(member), now, auth::SESSION_TTL)
            .unwrap();
        assert!(Permit::acquire(&counts, guest, &auth).is_none());
        for _ in 0..SESSION_RESERVE {
            guards.push(Permit::acquire(&counts, member, &auth).unwrap());
        }
        assert!(Permit::acquire(&counts, member, &auth).is_none());
        guards.pop();
        assert!(
            !auth
                .lock()
                .unwrap()
                .has_session(member, now + auth::SESSION_TTL)
        );
        auth.lock().unwrap().revoke(&auth::session_cookie(&id));
        assert!(Permit::acquire(&counts, member, &auth).is_none());
        drop(guards);
        assert_eq!(counts.lock().unwrap().total, 0);
        assert!(counts.lock().unwrap().peers.is_empty());
    }

    #[test]
    fn ipv6_host_requires_brackets_port_and_matching_origin() {
        let bound = SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, 8765)).to_string();
        let mut headers = HeaderMap::new();
        headers.insert("Host", "[::1]:8765".parse().unwrap());
        headers.insert("Origin", "http://[::1]:8765".parse().unwrap());
        assert!(check_authority(&headers, &Method::POST, &bound, &[]).is_ok());
        for host in ["::1:8765", "[::1]", "[::1]:8766", "[0:0:0:0:0:0:0:1]:8765"] {
            headers.insert("Host", host.parse().unwrap());
            assert!(check_authority(&headers, &Method::GET, &bound, &[]).is_err());
        }
    }

    #[test]
    fn stalled_login_log_does_not_hold_auth() {
        let dir = tempfile::tempdir().unwrap();
        let ip = IpAddr::from([127, 0, 0, 1]);
        let now = Instant::now();
        let app = App::new(
            &Config::defaults(dir.path()),
            "a".repeat(64),
            dir.path().join("log"),
        );
        for _ in 0..4 {
            app.auth.lock().unwrap().failed(ip, now);
        }
        let mut headers = HeaderMap::new();
        headers.insert(
            "Content-Type",
            "application/x-www-form-urlencoded".parse().unwrap(),
        );
        std::thread::scope(|scope| {
            let log = app.logger.state.lock().unwrap();
            let login = scope.spawn(|| app.login(&headers, b"token=incorrect", ip, now));
            let deadline = Instant::now() + Duration::from_secs(2);
            let auth_accessible = loop {
                if app
                    .auth
                    .try_lock()
                    .is_ok_and(|mut auth| auth.limited(ip, now))
                {
                    break true;
                }
                if Instant::now() >= deadline {
                    break false;
                }
                std::thread::yield_now();
            };
            drop(log);
            assert_eq!(login.join().unwrap().code, 401);
            assert!(auth_accessible);
        });
    }
}
