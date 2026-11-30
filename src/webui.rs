//! Minimal local HTTP server that serves the static WebUI and bridges API
//! calls to the daemon's control socket.
//!
//! This is the Magisk/APatch WebUI backend. KernelSU hosts the WebUI through
//! its manager WebView; providers without a manager WebView fall back to this
//! loopback server. It binds only to 127.0.0.1 so the UI is reachable from the
//! device itself (via a browser or `adb forward`), never from the network.

use crate::config::Control;
use crate::unix::daemon;
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Default loopback port for the WebUI. Chosen to avoid ADB (5555), the
/// control plane, and well-known Android service ports.
pub const PORT: u16 = 8927;

/// Serve the WebUI forever. `assets` is the built WebUI directory
/// (`module/webroot` in the installed module), `state` is the daemon state
/// directory containing `control.sock`.
pub fn serve(assets: &Path, state: &Path) -> Result<()> {
    let addr = format!("127.0.0.1:{PORT}");
    let listener = TcpListener::bind(&addr)
        .with_context(|| format!("cannot bind WebUI to {addr}"))?;
    eprintln!("altdb: WebUI listening on http://{addr}");
    for stream in listener.incoming() {
        let mut stream = match stream {
            Ok(s) => s,
            Err(_) => continue,
        };
        let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
        if let Err(e) = handle(&mut stream, assets, state) {
            let body = format!("{{\"ok\":false,\"error\":\"{}\"}}", escape(&e.to_string()));
            let _ = write_response(&mut stream, 500, "application/json", body.as_bytes());
            let _ = e;
        }
    }
    Ok(())
}

fn escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

fn handle(stream: &mut std::net::TcpStream, assets: &Path, state: &Path) -> Result<()> {
    let request = read_request(stream)?;
    let (method, target, body) = request;
    // Strip query string.
    let path = target.split('?').next().unwrap_or("/");
    let path = if path.is_empty() { "/" } else { path };

    if let Some(rest) = path.strip_prefix("/api/") {
        // api() already returns the daemon's reply envelope ({"ok":…}). Report
        // transport failures in the same envelope with HTTP 200: a 5xx would
        // reach the browser as a bare status code and the UI could only render
        // its generic "service unavailable" string, hiding the real reason
        // (missing control.sock, permission error, malformed request, …).
        let reply = match api(&method, rest, &body, state) {
            Ok(value) => value,
            Err(e) => json!({ "ok": false, "error": e.to_string() }),
        };
        write_response(stream, 200, "application/json", reply.to_string().as_bytes())?;
        return Ok(());
    }

    if method != "GET" && method != "HEAD" {
        write_response(stream, 405, "text/plain", b"method not allowed")?;
        return Ok(());
    }
    serve_static(stream, assets, path)
}

/// Read one HTTP request head and body. Returns (method, target, body).
fn read_request(
    stream: &mut std::net::TcpStream,
) -> Result<(String, String, Vec<u8>)> {
    let mut buf = Vec::with_capacity(1024);
    let mut tmp = [0u8; 1024];
    let header_end;
    loop {
        let n = stream.read(&mut tmp)?;
        ensure!(n > 0, "client closed connection");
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
    Ok((method, target, body))
}

fn find_double_crlf(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

/// Dispatch an API call. POST carries a JSON control object as the body;
/// GET carries the operation name in the path.
fn api(method: &str, rest: &str, body: &[u8], state: &Path) -> Result<Value> {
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

fn serve_static(stream: &mut std::net::TcpStream, assets: &Path, path: &str) -> Result<()> {
    let rel = path.trim_start_matches('/');
    let rel = if rel.is_empty() { "index.html" } else { rel };
    let file = sanitize(assets, rel)?;
    if !file.is_file() {
        // SPA fallback to index.html for client-side routes.
        let index = sanitize(assets, "index.html")?;
        if index.is_file() {
            return send_file(stream, &index);
        }
        write_response(stream, 404, "text/plain", b"not found")?;
        return Ok(());
    }
    send_file(stream, &file)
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

fn send_file(stream: &mut std::net::TcpStream, file: &Path) -> Result<()> {
    let bytes = std::fs::read(file)?;
    let mime = mime_of(file);
    write_response(stream, 200, mime, &bytes)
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
    stream: &mut std::net::TcpStream,
    status: u16,
    content_type: &str,
    body: &[u8],
) -> Result<()> {
    let reason = match status {
        200 => "OK",
        404 => "Not Found",
        405 => "Method Not Allowed",
        500 => "Internal Server Error",
        _ => "OK",
    };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()?;
    Ok(())
}
