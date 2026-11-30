//! Minimal local HTTP server that serves the static WebUI and bridges API
//! calls to the daemon's control socket.
//!
//! This is the Magisk/APatch WebUI backend. KernelSU hosts the WebUI through
//! its manager WebView; providers without a manager WebView fall back to this
//! loopback server. It binds only to 127.0.0.1 so the UI is reachable from the
//! device itself (via a browser or `adb forward`), never from the network.
//!
//! One thread per connection. Browsers hold several sockets open at once
//! (preconnect, keep-alive) and a serial accept loop lets a silent socket delay
//! the next real request past the fetch timeout, which reaches the UI as
//! "Failed to fetch" with no server-side trace. Every request line is logged so
//! `webui.log` shows whether a call arrived at all.

use crate::config::Control;
use crate::unix::daemon;
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// Default loopback port for the WebUI. Chosen to avoid ADB (5555), the
/// control plane, and well-known Android service ports.
pub const PORT: u16 = 8927;

/// How long an accepted socket may stay silent before it is dropped. Browsers
/// preconnect speculatively and those sockets never send a request.
const IDLE_TIMEOUT: Duration = Duration::from_secs(3);

/// Counts throttled status polls so they appear roughly once a minute.
static POLL_COUNT: AtomicU64 = AtomicU64::new(0);

/// Serve the WebUI forever. `assets` is the built WebUI directory
/// (`module/webroot` in the installed module), `state` is the daemon state
/// directory containing `control.sock`.
pub fn serve(assets: &Path, state: &Path) -> Result<()> {
    // Fall forward instead of dying: the fixed port is a convenience for the
    // user, and losing the whole WebUI because something else holds 8927 would
    // leave Magisk/APatch users with no interface at all. The actual port is
    // logged and reported by /api/health.
    let mut listener = None;
    let mut last_err = None;
    for offset in 0..16u16 {
        let candidate = PORT.saturating_add(offset);
        let addr = format!("127.0.0.1:{candidate}");
        match TcpListener::bind(&addr) {
            Ok(l) => {
                // Stamp the version: after a module update the first question
                // is always whether the running build is the new one.
                eprintln!(
                    "altdb {}: WebUI listening on http://{addr}",
                    env!("CARGO_PKG_VERSION")
                );
                listener = Some(l);
                break;
            }
            Err(e) => {
                eprintln!("altdb: WebUI cannot bind {addr}: {e}");
                last_err = Some((addr, e));
            }
        }
    }
    let listener = match listener {
        Some(l) => l,
        None => {
            let (addr, e) = last_err.context("no candidate WebUI port")?;
            bail!("cannot bind WebUI to {addr}: {e}");
        }
    };
    let bound = listener.local_addr().map(|a| a.port()).unwrap_or(PORT);
    for stream in listener.incoming() {
        let stream = match stream {
            Ok(s) => s,
            Err(e) => {
                eprintln!("altdb: WebUI accept failed: {e}");
                continue;
            }
        };
        let assets = assets.to_path_buf();
        let state = state.to_path_buf();
        // A dropped client must not take the server down with it, so each
        // connection owns its thread and its own error.
        std::thread::spawn(move || {
            let _ = stream.set_read_timeout(Some(IDLE_TIMEOUT));
            let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
            if let Err(e) = handle(stream, &assets, &state, bound) {
                // A preconnect socket that closes early is routine; anything
                // else is worth seeing in webui.log when the UI cannot talk to
                // the server.
                let text = e.to_string();
                if text != "client closed connection" {
                    eprintln!("altdb: WebUI request failed: {text}");
                }
            }
        });
    }
    Ok(())
}

fn handle(mut stream: TcpStream, assets: &Path, state: &Path, port: u16) -> Result<()> {
    let request = match read_request(&mut stream)? {
        Some(r) => r,
        // Clean close: a preconnect socket that never sent a request.
        None => return Ok(()),
    };
    let (method, target, body) = request;
    // Strip query string.
    let path = target.split('?').next().unwrap_or("/");
    let path = if path.is_empty() { "/" } else { path };
    // The UI polls status once a second. Logging every poll would bury the
    // lines that matter, so throttle that one operation and log the rest.
    let op = serde_json::from_slice::<Value>(&body)
        .ok()
        .and_then(|v| v.get("op").and_then(Value::as_str).map(str::to_owned));
    let poll = method == "POST" && path == "/api/request" && op.as_deref() == Some("status");
    if !poll || POLL_COUNT.fetch_add(1, Ordering::Relaxed) % 60 == 0 {
        match &op {
            Some(name) => eprintln!("altdb: WebUI {method} {path} op={name}"),
            None => eprintln!("altdb: WebUI {method} {path}"),
        }
    }

    if method == "OPTIONS" {
        // A manager WebView can host the page under file:// or a custom
        // scheme; the browser then treats /api/* as cross-origin and sends a
        // preflight. Answer it or the real request never leaves the browser.
        write_response(&mut stream, 204, "text/plain", b"", false)?;
        return Ok(());
    }

    if let Some(rest) = path.strip_prefix("/api/") {
        // api() already returns the daemon's reply envelope ({"ok":…}). Report
        // transport failures in the same envelope with HTTP 200: a 5xx would
        // reach the browser as a bare status code and the UI could only render
        // its generic "service unavailable" string, hiding the real reason
        // (missing control.sock, permission error, malformed request, …).
        let reply = match api(&method, rest, &body, state, port) {
            Ok(value) => value,
            Err(e) => json!({ "ok": false, "error": e.to_string() }),
        };
        let head_only = method == "HEAD";
        write_response(&mut stream, 200, "application/json", reply.to_string().as_bytes(), head_only)?;
        return Ok(());
    }

    if method != "GET" && method != "HEAD" {
        write_response(&mut stream, 405, "text/plain", b"method not allowed", false)?;
        return Ok(());
    }
    if path == "/favicon.ico" {
        write_response(&mut stream, 204, "text/plain", b"", false)?;
        return Ok(());
    }
    serve_static(&mut stream, assets, path, method == "HEAD")
}

/// Read one HTTP request head and body. Returns (method, target, body).
/// `Ok(None)` means the peer closed without sending anything.
fn read_request(stream: &mut TcpStream) -> Result<Option<(String, String, Vec<u8>)>> {
    let mut buf = Vec::with_capacity(1024);
    let mut tmp = [0u8; 1024];
    let header_end;
    loop {
        let n = stream.read(&mut tmp)?;
        if n == 0 {
            // Closed before a complete head: nothing to answer.
            ensure!(!buf.is_empty(), "client closed connection");
            bail!("client closed mid-head");
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = find_double_crlf(&buf) {
            header_end = pos;
            break;
        }
        ensure!(buf.len() < 64 * 1024, "request head too large");
    }
    let head = std::str::from_utf8(&buf[..header_end])?;
    let mut lines = head.lines();
    let request_line = lines.next().context("empty request")?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next().context("missing method")?.to_owned();
    let target = parts.next().context("missing target")?.to_owned();
    // Parse Content-Length, then read the body into the returned vector.
    let mut body_len = 0usize;
    for line in lines {
        let lower = line.to_ascii_lowercase();
        if let Some(v) = lower.strip_prefix("content-length:") {
            body_len = v.trim().parse().unwrap_or(0);
        }
    }
    ensure!(body_len <= 1024 * 1024, "request body too large");
    // Bytes already read past the header belong to the body.
    let mut body: Vec<u8> = buf[header_end + 4..].to_vec();
    body.truncate(body_len);
    while body.len() < body_len {
        let n = stream.read(&mut tmp)?;
        ensure!(n > 0, "client closed mid-body");
        body.extend_from_slice(&tmp[..n.min(body_len - body.len())]);
    }
    Ok(Some((method, target, body)))
}

fn find_double_crlf(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

/// Dispatch an API call. POST carries a JSON control object as the body;
/// GET carries the operation name in the path.
fn api(method: &str, rest: &str, body: &[u8], state: &Path, port: u16) -> Result<Value> {
    // Health reports the pieces the UI cannot see when the control socket is
    // missing, and answers without touching the daemon.
    if method == "GET" && rest == "health" {
        let socket = state.join("control.sock");
        return Ok(json!({
            "ok": true,
            "data": {
                "port": port,
                "state": state.display().to_string(),
                "daemon_socket": socket.exists(),
            }
        }));
    }
    let request = match (method, rest) {
        ("GET", "status") => Control::Status,
        ("GET", "logs") => Control::Logs,
        ("POST", "pair-start") => Control::PairStart,
        ("POST", "pair-stop") => Control::PairStop,
        ("POST", "toggle") => Control::Toggle,
        ("POST", "stop") => Control::Stop,
        ("POST", "request") => {
            let control: Control = serde_json::from_slice(body)?;
            return daemon::control(state, &control);
        }
        _ => bail!("unsupported API route"),
    };
    daemon::control(state, &request)
}

fn serve_static(stream: &mut TcpStream, assets: &Path, path: &str, head_only: bool) -> Result<()> {
    let rel = path.trim_start_matches('/');
    let rel = if rel.is_empty() { "index.html" } else { rel };
    let file = sanitize(assets, rel)?;
    if !file.is_file() {
        // SPA fallback to index.html for client-side routes.
        let index = sanitize(assets, "index.html")?;
        if index.is_file() {
            return send_file(stream, &index, head_only);
        }
        write_response(stream, 404, "text/plain", b"not found", head_only)?;
        return Ok(());
    }
    send_file(stream, &file, head_only)
}

/// Resolve `rel` under `assets`, rejecting traversal.
fn sanitize(assets: &Path, rel: &str) -> Result<PathBuf> {
    let mut resolved = assets.to_path_buf();
    for part in rel.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        ensure!(part != "..", "path traversal rejected");
        resolved.push(part);
    }
    Ok(resolved)
}

fn send_file(stream: &mut TcpStream, file: &Path, head_only: bool) -> Result<()> {
    let bytes = std::fs::read(file)?;
    let mime = mime_of(file);
    write_response(stream, 200, mime, &bytes, head_only)
}

fn mime_of(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()) {
        Some("html") => "text/html; charset=utf-8",
        Some("js") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json") => "application/json",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("ico") => "image/x-icon",
        _ => "application/octet-stream",
    }
}

fn write_response(
    stream: &mut TcpStream,
    status: u16,
    content_type: &str,
    body: &[u8],
    head_only: bool,
) -> Result<()> {
    let reason = match status {
        200 => "OK",
        204 => "No Content",
        404 => "Not Found",
        405 => "Method Not Allowed",
        500 => "Internal Server Error",
        _ => "OK",
    };
    // Loopback-only server: the content is not a secret from the device's own
    // apps, and the WebView hosting this page has no origin we can predict.
    // Loopback-only server. The page may be hosted by a root manager under
    // file:// or a custom scheme, in which case every /api call is
    // cross-origin, so the allow-origin header cannot be narrowed.
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\n\
         Content-Type: {content_type}\r\n\
         Content-Length: {}\r\n\
         Connection: close\r\n\
         Cache-Control: no-store\r\n\
         Access-Control-Allow-Origin: *\r\n\
         Access-Control-Allow-Methods: GET, POST, OPTIONS\r\n\
         Access-Control-Allow-Headers: Content-Type\r\n\
         Access-Control-Allow-Private-Network: true\r\n\
         \r\n",
        body.len()
    );
    stream.write_all(head.as_bytes())?;
    if !head_only {
        stream.write_all(body)?;
    }
    stream.flush()?;
    Ok(())
}
