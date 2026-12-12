//! The phone remote's listener (ADR-037): a deliberately small HTTP/1.1
//! server on `PORT`. It serves the phone page and hands `/api/*` calls to
//! the adapter, which answers them on its main thread.
//!
//! It takes one connection at a time and closes each after one answer,
//! with short timeouts and small size limits. It answers only peers on the
//! local network (`local_peer`), and only requests addressed to a `.local`
//! name, an IP address or `localhost` (`host_ok`), which stops another web
//! site from reaching it through DNS rebinding.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

/// How long a client may take to send its request, or to take the reply.
const TIMEOUT: Duration = Duration::from_secs(3);
/// The request line and headers, at most.
const MAX_HEAD: usize = 8 * 1024;
/// A body, at most: a sealed request is a few hundred bytes, or a few
/// thousand when it sets the app groups.
const MAX_BODY: usize = 32 * 1024;

const PAGE: &str = include_str!("page.html");
const ICON: &[u8] = include_bytes!("icon.png");
/// The page's typefaces (SIL Open Font License, `fonts/OFL-*.txt`), served
/// by Focal like everything else on the page: Sora for titles and numbers,
/// Instrument Sans for the rest, in Latin and Latin Extended.
const FONTS: [(&str, &[u8]); 3] = [
    ("/fonts/sora.woff2", include_bytes!("fonts/sora-latin.woff2")),
    ("/fonts/instrument-sans.woff2", include_bytes!("fonts/instrument-sans-latin.woff2")),
    ("/fonts/instrument-sans-ext.woff2", include_bytes!("fonts/instrument-sans-latin-ext.woff2")),
];
/// No `start_url`: the icon then opens the address the page had when it
/// was added, which carries the Home Screen app's invite (`page.html`).
const MANIFEST: &str = r##"{"name":"Focal","short_name":"Focal","display":"standalone","background_color":"#000000","theme_color":"#000000","icons":[{"src":"/icon.png","sizes":"180x180","type":"image/png"}]}"##;

/// The page may run only its own inline script and talk only to Focal.
const CSP: &str = "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'; \
                   img-src 'self' data:; font-src 'self'; manifest-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

/// Answers an API call: its path, body and the address it came from, to
/// an HTTP status and JSON.
pub type Handler = Arc<dyn Fn(&str, &[u8], IpAddr) -> (u16, String) + Send + Sync>;

/// The networks this machine is on, as (address, prefix length): peers on
/// them count as local even with global addresses (IPv6 on a home network).
pub type Networks = Arc<dyn Fn() -> Vec<(IpAddr, u8)> + Send + Sync>;

/// A running listener. Dropping it does not stop it; call `stop`.
pub struct Server {
    stop: Arc<AtomicBool>,
    port: u16,
    /// This machine, in the listener's address family.
    loopback: IpAddr,
    thread: Option<JoinHandle<()>>,
}

impl Server {
    /// Listen on `port`, on every address. The IPv6 socket takes IPv4 too
    /// on macOS and Linux; on Windows it takes IPv6 only unless told
    /// otherwise (`dual_stack`).
    pub fn start(port: u16, handler: Handler, networks: Networks) -> std::io::Result<Server> {
        let listener = bind(port)?;
        let local = listener.local_addr()?;
        let port = local.port();
        let loopback = if local.is_ipv6() {
            IpAddr::V6(Ipv6Addr::LOCALHOST)
        } else {
            IpAddr::V4(Ipv4Addr::LOCALHOST)
        };
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let thread = std::thread::Builder::new()
            .name("focal-phone".into())
            .spawn(move || {
                for stream in listener.incoming() {
                    if stopping.load(Ordering::SeqCst) {
                        break;
                    }
                    match stream {
                        Ok(stream) => serve(stream, &handler, &networks),
                        Err(e) => log::debug!("phone: {e}"),
                    }
                }
            })?;
        log::info!("phone: listening on port {port}");
        Ok(Server {
            stop,
            port,
            loopback,
            thread: Some(thread),
        })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// The address that reaches this server from this machine.
    pub fn loopback(&self) -> SocketAddr {
        SocketAddr::new(self.loopback, self.port)
    }

    /// Stop listening and close the port. Waits for the connection in
    /// hand, at most `TIMEOUT`.
    pub fn stop(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Wake the accept loop so it sees the flag.
        let _ = TcpStream::connect_timeout(&self.loopback(), Duration::from_millis(500));
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        log::info!("phone: stopped listening");
    }
}

fn bind(port: u16) -> std::io::Result<TcpListener> {
    #[cfg(windows)]
    if let Ok(listener) = dual_stack(port) {
        return Ok(listener);
    }
    TcpListener::bind(SocketAddr::from((Ipv6Addr::UNSPECIFIED, port)))
        .or_else(|_| TcpListener::bind(SocketAddr::from((Ipv4Addr::UNSPECIFIED, port))))
}

/// One IPv6 socket that takes IPv4 too (`IPV6_V6ONLY` off), as macOS's
/// does by default. IPv4 peers then arrive as `::ffff:a.b.c.d`.
#[cfg(windows)]
fn dual_stack(port: u16) -> std::io::Result<TcpListener> {
    use socket2::{Domain, Protocol, Socket, Type};
    let socket = Socket::new(Domain::IPV6, Type::STREAM, Some(Protocol::TCP))?;
    socket.set_only_v6(false)?;
    socket.bind(&SocketAddr::from((Ipv6Addr::UNSPECIFIED, port)).into())?;
    socket.listen(16)?;
    Ok(socket.into())
}

/// The page, telling it which system it runs on: the words differ
/// ("your PC", Ctrl and Alt), and it has to know before pairing, when it
/// has no state yet. On the Mac it goes out as it is.
fn page() -> std::borrow::Cow<'static, str> {
    if cfg!(windows) {
        std::borrow::Cow::Owned(PAGE.replacen("<html lang=\"en\">", "<html lang=\"en\" data-platform=\"windows\">", 1))
    } else {
        std::borrow::Cow::Borrowed(PAGE)
    }
}

/// `ip` as one address per peer: an IPv4 peer on the IPv6 socket comes as
/// `::ffff:a.b.c.d`, and is the same peer as `a.b.c.d`.
pub fn canonical(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
        v4 => v4,
    }
}

/// Whether `ip` is a peer to answer: this machine, a private or
/// link-local address, carrier-grade NAT space (Tailscale uses it), or an
/// address on one of `networks`.
pub fn local_peer(ip: IpAddr, networks: &[(IpAddr, u8)]) -> bool {
    let ip = canonical(ip);
    let private = match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || (o[0] == 100 && (o[1] & 0xc0) == 64)
        }
        // Loopback, unique local (fc00::/7), link-local (fe80::/10).
        IpAddr::V6(v6) => {
            v6.is_loopback()
                || (v6.segments()[0] & 0xfe00) == 0xfc00
                || (v6.segments()[0] & 0xffc0) == 0xfe80
        }
    };
    private
        || networks
            .iter()
            .any(|(net, len)| same_network(ip, *net, *len))
}

fn same_network(a: IpAddr, b: IpAddr, len: u8) -> bool {
    let (a, b, bits): (u128, u128, u8) = match (a, b) {
        (IpAddr::V4(a), IpAddr::V4(b)) => (u32::from(a).into(), u32::from(b).into(), 32),
        (IpAddr::V6(a), IpAddr::V6(b)) => (a.into(), b.into(), 128),
        _ => return false,
    };
    // A /0 "network" would be everyone; a host route says nothing.
    if len == 0 || len >= bits {
        return false;
    }
    let shift = bits - len;
    (a >> shift) == (b >> shift)
}

/// Whether the Host header names this machine as a phone would: a
/// `.local` name, an IP address, or `localhost`, with any port.
pub fn host_ok(host: &str) -> bool {
    let name = if let Some(rest) = host.strip_prefix('[') {
        // [v6]:port
        return rest
            .split(']')
            .next()
            .is_some_and(|a| a.parse::<Ipv6Addr>().is_ok());
    } else {
        host.rsplit_once(':').map_or(host, |(h, port)| {
            if port.bytes().all(|b| b.is_ascii_digit()) {
                h
            } else {
                host
            }
        })
    };
    let name = name.trim_end_matches('.').to_ascii_lowercase();
    name.parse::<Ipv4Addr>().is_ok()
        || name == "localhost"
        || (name.ends_with(".local")
            && name.len() > 6
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.'))
}

/// A request, as much of it as the server reads.
#[derive(Debug, PartialEq)]
struct Request {
    method: String,
    path: String,
    host: Option<String>,
    body: Vec<u8>,
}

/// Read one request from `r`, within the limits.
fn read_request(r: &mut impl BufRead) -> Result<Request, (u16, &'static str)> {
    let mut head = Vec::new();
    // Lines until the blank one, counting everything against MAX_HEAD.
    let mut lines = Vec::new();
    loop {
        let mut line = Vec::new();
        let n = r
            .by_ref()
            .take((MAX_HEAD - head.len()) as u64 + 1)
            .read_until(b'\n', &mut line)
            .map_err(|_| (408, "Request Timeout"))?;
        if n == 0 {
            return Err((400, "Bad Request"));
        }
        head.extend_from_slice(&line);
        if head.len() > MAX_HEAD {
            return Err((431, "Request Header Fields Too Large"));
        }
        let text = String::from_utf8(line).map_err(|_| (400, "Bad Request"))?;
        let text = text.trim_end_matches(['\r', '\n']).to_string();
        if text.is_empty() {
            break;
        }
        lines.push(text);
    }
    let mut first = lines.first().ok_or((400, "Bad Request"))?.split(' ');
    let (Some(method), Some(path), Some(version), None) =
        (first.next(), first.next(), first.next(), first.next())
    else {
        return Err((400, "Bad Request"));
    };
    if !version.starts_with("HTTP/1.") {
        return Err((505, "HTTP Version Not Supported"));
    }
    let mut host = None;
    let mut length = 0usize;
    for line in &lines[1..] {
        let Some((name, value)) = line.split_once(':') else {
            return Err((400, "Bad Request"));
        };
        let value = value.trim();
        match name.trim().to_ascii_lowercase().as_str() {
            "host" => host = Some(value.to_string()),
            "content-length" => length = value.parse().map_err(|_| (400, "Bad Request"))?,
            "transfer-encoding" => return Err((411, "Length Required")),
            _ => {}
        }
    }
    if length > MAX_BODY {
        return Err((413, "Content Too Large"));
    }
    let mut body = vec![0; length];
    r.read_exact(&mut body)
        .map_err(|_| (408, "Request Timeout"))?;
    // The query and fragment don't matter to any route.
    let path = path.split(['?', '#']).next().unwrap_or("/").to_string();
    Ok(Request {
        method: method.to_string(),
        path,
        host,
        body,
    })
}

/// The reply to `request`: status, content type and body.
fn route(request: &Request, handler: &Handler, peer: IpAddr) -> (u16, &'static str, Vec<u8>) {
    if !request.host.as_deref().is_some_and(host_ok) {
        return (
            421,
            "text/plain; charset=utf-8",
            b"Open Focal's page by the address its QR code shows.".to_vec(),
        );
    }
    match (request.method.as_str(), request.path.as_str()) {
        ("GET", "/" | "/index.html") => (200, "text/html; charset=utf-8", page().as_bytes().to_vec()),
        (
            "GET",
            "/icon.png"
            | "/apple-touch-icon.png"
            | "/apple-touch-icon-precomposed.png"
            | "/favicon.ico",
        ) => (200, "image/png", ICON.to_vec()),
        ("GET", path) if FONTS.iter().any(|(p, _)| *p == path) => {
            let font = FONTS.iter().find(|(p, _)| *p == path).map_or(&[][..], |(_, f)| *f);
            (200, "font/woff2", font.to_vec())
        }
        ("GET", "/manifest.webmanifest") => (
            200,
            "application/manifest+json",
            MANIFEST.as_bytes().to_vec(),
        ),
        ("POST", path) if path.starts_with("/api/") => {
            let (code, json) = handler(path, &request.body, peer);
            (code, "application/json", json.into_bytes())
        }
        ("GET", _) => (404, "text/plain; charset=utf-8", b"Not found".to_vec()),
        _ => (
            405,
            "text/plain; charset=utf-8",
            b"Method not allowed".to_vec(),
        ),
    }
}

fn serve(stream: TcpStream, handler: &Handler, networks: &Networks) {
    let peer = match stream.peer_addr() {
        Ok(p) => canonical(p.ip()),
        Err(_) => return,
    };
    if !local_peer(peer, &networks()) {
        log::warn!("phone: refused a connection from {peer}, which is not on this network");
        let _ = stream.shutdown(Shutdown::Both);
        return;
    }
    let _ = stream.set_read_timeout(Some(TIMEOUT));
    let _ = stream.set_write_timeout(Some(TIMEOUT));
    let (code, kind, body) = match read_request(&mut BufReader::new(&stream)) {
        Ok(request) => route(&request, handler, peer),
        Err((code, reason)) => (
            code,
            "text/plain; charset=utf-8",
            reason.as_bytes().to_vec(),
        ),
    };
    let mut out = &stream;
    let head = format!(
        "HTTP/1.1 {code} {}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\n\
         Content-Security-Policy: {CSP}\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\n\r\n",
        reason(code),
        body.len()
    );
    let _ = out
        .write_all(head.as_bytes())
        .and_then(|_| out.write_all(&body))
        .and_then(|_| out.flush());
    let _ = stream.shutdown(Shutdown::Both);
}

fn reason(code: u16) -> &'static str {
    match code {
        200 => "OK",
        202 => "Accepted",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        409 => "Conflict",
        410 => "Gone",
        411 => "Length Required",
        413 => "Content Too Large",
        421 => "Misdirected Request",
        422 => "Unprocessable Content",
        431 => "Request Header Fields Too Large",
        505 => "HTTP Version Not Supported",
        _ => "Error",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str) -> Result<Request, (u16, &'static str)> {
        read_request(&mut BufReader::new(text.as_bytes()))
    }

    #[test]
    fn page_says_its_platform() {
        assert!(PAGE.contains("<html lang=\"en\">"), "page() looks for this tag");
        assert_eq!(page().contains("data-platform=\"windows\""), cfg!(windows));
    }

    #[test]
    fn peers() {
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        for ok in [
            "127.0.0.1",
            "192.168.1.20",
            "10.0.0.5",
            "172.20.1.1",
            "169.254.3.3",
            "100.101.102.103",
            "::1",
            "fe80::1",
            "fd7a:115c:a1e0::1",
            "::ffff:192.168.1.9",
        ] {
            assert!(local_peer(ip(ok), &[]), "{ok}");
        }
        for no in [
            "8.8.8.8",
            "172.32.0.1",
            "100.128.0.1",
            "2001:db8::1",
            "::ffff:8.8.8.8",
        ] {
            assert!(!local_peer(ip(no), &[]), "{no}");
        }
        // A global IPv6 address on this machine's own network.
        let home = [(ip("2a02:1234:5678:9a00::10"), 64)];
        assert!(local_peer(ip("2a02:1234:5678:9a00:abcd::1"), &home));
        assert!(!local_peer(ip("2a02:1234:5678:9b00::1"), &home));
        // Neither /0 nor a host route makes everyone local.
        assert!(!local_peer(ip("8.8.8.8"), &[(ip("1.2.3.4"), 0)]));
        assert!(!local_peer(ip("2a02::1"), &[(ip("2a02::1"), 128)]));
    }

    #[test]
    fn hosts() {
        for ok in [
            "macbook.local:7419",
            "MacBook-Pro.local",
            "192.168.1.20:7419",
            "[fe80::1]:7419",
            "localhost:7419",
            "mac.local.:7419",
        ] {
            assert!(host_ok(ok), "{ok}");
        }
        for no in [
            "evil.example:7419",
            "local",
            ".local",
            "evil.example",
            "a.local@evil:1",
            "[nope]:1",
        ] {
            assert!(!host_ok(no), "{no}");
        }
    }

    #[test]
    fn requests() {
        let r = read(
            "POST /api/command?x=1 HTTP/1.1\r\nHost: mac.local:7419\r\nContent-Length: 2\r\n\r\n{}",
        )
        .unwrap();
        assert_eq!(
            r,
            Request {
                method: "POST".into(),
                path: "/api/command".into(),
                host: Some("mac.local:7419".into()),
                body: b"{}".to_vec()
            }
        );
        assert_eq!(read("GET / HTTP/2\r\n\r\n").unwrap_err().0, 505);
        assert_eq!(read("GET /\r\n\r\n").unwrap_err().0, 400);
        assert_eq!(
            read("POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n")
                .unwrap_err()
                .0,
            411
        );
        assert_eq!(
            read(&format!(
                "POST / HTTP/1.1\r\nContent-Length: {}\r\n\r\n",
                MAX_BODY + 1
            ))
            .unwrap_err()
            .0,
            413
        );
        assert_eq!(
            read(&format!(
                "GET / HTTP/1.1\r\nX: {}\r\n\r\n",
                "a".repeat(MAX_HEAD)
            ))
            .unwrap_err()
            .0,
            431
        );
        // Cut off before the body ends.
        assert_eq!(
            read("POST / HTTP/1.1\r\nContent-Length: 10\r\n\r\n{}")
                .unwrap_err()
                .0,
            408
        );
    }

    #[test]
    fn routes() {
        let handler: Handler =
            Arc::new(|path, body, peer| (200, format!("{path}:{}:{peer}", body.len())));
        let peer = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 23));
        let req = |method: &str, path: &str, host: &str| Request {
            method: method.into(),
            path: path.into(),
            host: Some(host.into()),
            body: b"abc".to_vec(),
        };
        assert_eq!(
            route(&req("GET", "/", "mac.local:7419"), &handler, peer).0,
            200
        );
        assert_eq!(
            route(
                &req("POST", "/api/command", "mac.local:7419"),
                &handler,
                peer
            )
            .2,
            b"/api/command:3:192.168.1.23"
        );
        // DNS rebinding: another site's name pointing at this machine.
        assert_eq!(
            route(
                &req("POST", "/api/command", "evil.example:7419"),
                &handler,
                peer
            )
            .0,
            421
        );
        assert_eq!(
            route(
                &Request {
                    host: None,
                    ..req("GET", "/", "")
                },
                &handler,
                peer
            )
            .0,
            421
        );
        assert_eq!(
            route(&req("DELETE", "/", "mac.local"), &handler, peer).0,
            405
        );
        assert_eq!(
            route(&req("GET", "/secret", "mac.local"), &handler, peer).0,
            404
        );
        // The page's fonts come from Focal too, and are real WOFF2 files.
        for (path, _) in FONTS {
            let (code, kind, body) = route(&req("GET", path, "mac.local"), &handler, peer);
            assert_eq!((code, kind), (200, "font/woff2"), "{path}");
            assert_eq!(&body[..4], b"wOF2", "{path}");
        }
        assert_eq!(route(&req("GET", "/fonts/other.woff2", "mac.local"), &handler, peer).0, 404);
    }

    /// A real socket: the page, an API call, and stopping.
    #[test]
    fn listens_and_stops() {
        let handler: Handler = Arc::new(|_, _, _| (200, "{\"ok\":true}".into()));
        let server = Server::start(0, handler, Arc::new(Vec::new)).unwrap();
        let at = server.loopback();
        let get = |req: &str| {
            let mut s = TcpStream::connect(at).unwrap();
            s.write_all(req.as_bytes()).unwrap();
            let mut out = String::new();
            s.read_to_string(&mut out).unwrap();
            out
        };
        let page = get("GET / HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert!(page.starts_with("HTTP/1.1 200 OK\r\n"), "{page}");
        assert!(page.contains("Connection: close") && page.contains("Content-Security-Policy"));
        let api =
            get("POST /api/command HTTP/1.1\r\nHost: localhost\r\nContent-Length: 2\r\n\r\n{}");
        assert!(api.ends_with("{\"ok\":true}"), "{api}");
        server.stop();
        assert!(TcpStream::connect(at).is_err());
    }

    /// One socket answers IPv4 and IPv6, on Windows as on the Mac: a
    /// phone may come over either.
    #[test]
    fn takes_ipv4_and_ipv6() {
        let handler: Handler = Arc::new(|_, _, _| (200, "{}".into()));
        let server = Server::start(0, handler, Arc::new(Vec::new)).unwrap();
        let port = server.port();
        for at in [SocketAddr::from((Ipv4Addr::LOCALHOST, port)), SocketAddr::from((Ipv6Addr::LOCALHOST, port))] {
            let mut s = TcpStream::connect(at).unwrap_or_else(|e| panic!("{at}: {e}"));
            s.write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n").unwrap();
            let mut out = String::new();
            s.read_to_string(&mut out).unwrap();
            assert!(out.starts_with("HTTP/1.1 200 OK\r\n"), "{at}: {out}");
        }
        server.stop();
    }
}
