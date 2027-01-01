//! Python の `urllib.request.urlopen(url, timeout=…)` と同じ取り方(GET だけ)。
//!
//! 同じにしてあること:
//! - 送る頭(Host・User-Agent・Accept-Encoding: identity・Connection: close)
//! - 転送(301・302・303・307・308 を10回まで。同じ先へ5回目で止める)。2xx 以外は `Http` の失敗
//! - プロキシ: 環境変数(`*_proxy`・`no_proxy`)が先。無ければ Windows のインターネット設定(ProxyEnable・ProxyServer・ProxyOverride)
//! - 失敗の文言: 接続できないときの理由は Python の書き方(`[Errno 111] Connection refused`・`[WinError 10061] …`・
//!   `[Errno 11001] getaddrinfo failed`・`timed out`)
//!
//! 同じにできないこと(台帳に書く): TLS の失敗の文言(Python は OpenSSL の文、こちらは OS の TLS の文)・
//! 名前を引き直した別名(`getfqdn`)でのプロキシ除外・SOCKS。
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

pub const USER_AGENT: &str = "Python-urllib/3.12";

#[derive(Debug, Clone, PartialEq)]
pub enum UrlFail {
    /// 2xx 以外が返った(`urllib.error.HTTPError`)
    Http(u16),
    /// つながらない(`urllib.error.URLError`。中身は `exc.reason` の文)
    Url(String),
    /// そのほか(`str(exc)`)
    Other(String),
}

pub struct Got {
    pub content_type: String,
    pub body: Vec<u8>,
}

struct Url {
    scheme: String,
    host: String,
    port: u16,
    target: String,
    userinfo: String,
}

fn parse(url: &str) -> Result<Url, UrlFail> {
    let (scheme, rest) = url.split_once("://").ok_or_else(|| UrlFail::Other(format!("unknown url type: {}", crate::pyjson::py_repr_str(url))))?;
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return Err(UrlFail::Url(format!("unknown url type: {scheme}")));
    }
    let (authority, path) = match rest.find(['/', '?', '#']) {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    let path = path.split('#').next().unwrap_or("");
    let (userinfo, hostport) = match authority.rsplit_once('@') {
        Some((u, h)) => (u.to_string(), h),
        None => (String::new(), authority),
    };
    let default = if scheme == "https" { 443 } else { 80 };
    let (host, port) = if let Some(h) = hostport.strip_prefix('[') {
        let (h, tail) = h.split_once(']').unwrap_or((h, ""));
        (h.to_string(), tail.strip_prefix(':').and_then(|p| p.parse().ok()).unwrap_or(default))
    } else {
        match hostport.rsplit_once(':') {
            Some((h, p)) if !p.is_empty() => (h.to_string(), p.parse().map_err(|_| UrlFail::Other(format!("nonnumeric port: '{p}'")))?),
            Some((h, _)) => (h.to_string(), default),
            None => (hostport.to_string(), default),
        }
    };
    if host.is_empty() {
        return Err(UrlFail::Url("no host given".into()));
    }
    let target = if path.is_empty() { "/".to_string() } else if path.starts_with('?') { format!("/{path}") } else { path.to_string() };
    Ok(Url { scheme, host, port, target, userinfo })
}

// ------------------------------------------------------------------ プロキシ
#[derive(Default, Debug, Clone)]
struct Proxies {
    map: Vec<(String, String)>,
    from_env: bool,
    no_proxy: String,
    override_list: String,
}

fn env_proxies() -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let put = |out: &mut Vec<(String, String)>, k: String, v: String| match out.iter_mut().find(|(n, _)| *n == k) {
        Some(slot) => slot.1 = v,
        None => out.push((k, v)),
    };
    let vars: Vec<(String, String)> = std::env::vars().collect();
    for (name, value) in &vars {
        let lower = name.to_lowercase();
        if !value.is_empty() && lower.ends_with("_proxy") {
            put(&mut out, lower[..lower.len() - 6].to_string(), value.clone());
        }
    }
    if vars.iter().any(|(n, _)| n == "REQUEST_METHOD") {
        out.retain(|(k, _)| k != "http");
    }
    for (name, value) in &vars {
        if name.ends_with("_proxy") && *name == name.to_lowercase() {
            let key = name[..name.len() - 6].to_string();
            if value.is_empty() {
                out.retain(|(k, _)| *k != key);
            } else {
                put(&mut out, key, value.clone());
            }
        }
    }
    out
}

#[cfg(windows)]
fn registry() -> (u32, String, String) {
    use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RRF_RT_REG_SZ};
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let key = wide("Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings");
    let dword = |name: &str| -> u32 {
        let mut v: u32 = 0;
        let mut size = 4u32;
        let ok = unsafe { RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), wide(name).as_ptr(), RRF_RT_REG_DWORD, std::ptr::null_mut(), &mut v as *mut u32 as *mut _, &mut size) };
        if ok == 0 { v } else { 0 }
    };
    let text = |name: &str| -> String {
        let mut buf = vec![0u16; 4096];
        let mut size = (buf.len() * 2) as u32;
        let ok = unsafe { RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), wide(name).as_ptr(), RRF_RT_REG_SZ, std::ptr::null_mut(), buf.as_mut_ptr() as *mut _, &mut size) };
        if ok != 0 {
            return String::new();
        }
        let n = (size as usize / 2).saturating_sub(1);
        String::from_utf16_lossy(&buf[..n.min(buf.len())])
    };
    (dword("ProxyEnable"), text("ProxyServer"), text("ProxyOverride"))
}

#[cfg(not(windows))]
fn registry() -> (u32, String, String) {
    (0, String::new(), String::new())
}

fn has_scheme(address: &str) -> bool {
    match address.find("://") {
        Some(i) => i > 0 && !address[..i].contains(['/', ':']),
        None => false,
    }
}

fn proxies() -> Proxies {
    let env = env_proxies();
    if !env.is_empty() {
        let no_proxy = env.iter().find(|(k, _)| k == "no").map(|x| x.1.clone()).unwrap_or_default();
        return Proxies { map: env, from_env: true, no_proxy, override_list: String::new() };
    }
    let (enable, server, overrides) = registry();
    let mut map = Vec::new();
    if enable != 0 && !server.is_empty() {
        let server = if !server.contains('=') && !server.contains(';') { format!("http={0};https={0};ftp={0}", server) } else { server };
        for p in server.split(';') {
            let Some((protocol, address)) = p.split_once('=') else { continue };
            let mut address = address.to_string();
            if !has_scheme(&address) {
                if ["http", "https", "ftp"].contains(&protocol) {
                    address = format!("http://{address}");
                } else if protocol == "socks" {
                    address = format!("socks://{address}");
                }
            }
            map.retain(|(k, _): &(String, String)| k != protocol);
            map.push((protocol.to_string(), address));
        }
    }
    Proxies { map, from_env: false, no_proxy: String::new(), override_list: if enable != 0 { overrides } else { String::new() } }
}

/// Python の `proxy_bypass_environment`
fn bypass_env(host: &str, port: u16, no_proxy: &str) -> bool {
    if no_proxy == "*" {
        return true;
    }
    let host = host.to_lowercase();
    let hostport = format!("{host}:{port}");
    for name in no_proxy.split(',') {
        let name = name.trim();
        if name.is_empty() {
            continue;
        }
        let name = name.trim_start_matches('.').to_lowercase();
        if hostport == name || host == name {
            return true;
        }
        let dotted = format!(".{name}");
        if hostport.ends_with(&dotted) || host.ends_with(&dotted) {
            return true;
        }
    }
    false
}

/// Python の `proxy_bypass_registry`(`getfqdn` は引かない)
fn bypass_registry(host: &str, overrides: &str) -> bool {
    if overrides.is_empty() {
        return false;
    }
    let mut names = vec![host.to_string()];
    if let Ok(mut addrs) = (host, 0u16).to_socket_addrs() {
        if let Some(a) = addrs.find(|a| a.is_ipv4()) {
            let ip = a.ip().to_string();
            if ip != host {
                names.push(ip);
            }
        }
    }
    for test in overrides.split(';') {
        if test == "<local>" {
            if !host.contains('.') {
                return true;
            }
        }
        if glob_match(test, &names) {
            return true;
        }
    }
    false
}

/// `re.match(test(. → \., * → .*, ? → .), 値, re.I)`(先頭から合えばよい)
fn glob_match(test: &str, names: &[String]) -> bool {
    fn m(p: &[char], s: &[char]) -> bool {
        match p.first() {
            None => true,
            Some('*') => (0..=s.len()).any(|i| m(&p[1..], &s[i..])),
            Some('?') => !s.is_empty() && m(&p[1..], &s[1..]),
            Some(c) => !s.is_empty() && s[0].to_lowercase().eq(c.to_lowercase()) && m(&p[1..], &s[1..]),
        }
    }
    let p: Vec<char> = test.chars().collect();
    names.iter().any(|n| m(&p, &n.chars().collect::<Vec<_>>()))
}

// ------------------------------------------------------------------ 失敗の文言(Python の `exc.reason`)
fn os_reason(e: &std::io::Error) -> String {
    if e.kind() == std::io::ErrorKind::TimedOut || e.kind() == std::io::ErrorKind::WouldBlock {
        return "timed out".into();
    }
    match e.raw_os_error() {
        Some(code) => {
            let text = e.to_string();
            let msg = text.rsplit_once(" (os error").map(|x| x.0).unwrap_or(&text).to_string();
            if cfg!(windows) && code >= 10000 {
                // Python は Windows の文の最後の「.」と改行を落とす
                format!("[WinError {code}] {}", msg.trim_end_matches(['.', ' ', '\r', '\n']))
            } else {
                format!("[Errno {code}] {msg}")
            }
        }
        None => e.to_string(),
    }
}

fn resolve_fail(e: &std::io::Error) -> String {
    if cfg!(windows) {
        let code = e.raw_os_error().unwrap_or(11001);
        return format!("[Errno {code}] getaddrinfo failed");
    }
    let text = e.to_string();
    for (msg, code) in [("Name or service not known", -2), ("Temporary failure in name resolution", -3),
                        ("No address associated with hostname", -5), ("Servname not supported", -8)] {
        if text.contains(msg) {
            return format!("[Errno {code}] {msg}");
        }
    }
    text
}

// ------------------------------------------------------------------ 1回の取り
enum Stream {
    Plain(TcpStream),
    Tls(Box<native_tls::TlsStream<TcpStream>>),
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Stream::Plain(s) => s.read(buf),
            Stream::Tls(s) => s.read(buf),
        }
    }
}
impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Stream::Plain(s) => s.write(buf),
            Stream::Tls(s) => s.write(buf),
        }
    }
    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Stream::Plain(s) => s.flush(),
            Stream::Tls(s) => s.flush(),
        }
    }
}

fn connect(host: &str, port: u16, timeout: Duration) -> Result<TcpStream, UrlFail> {
    let addrs: Vec<_> = (host, port).to_socket_addrs().map_err(|e| UrlFail::Url(resolve_fail(&e)))?.collect();
    let mut last = None;
    for a in addrs {
        match TcpStream::connect_timeout(&a, timeout) {
            Ok(s) => {
                let _ = s.set_read_timeout(Some(timeout));
                let _ = s.set_write_timeout(Some(timeout));
                return Ok(s);
            }
            Err(e) => last = Some(e),
        }
    }
    Err(UrlFail::Url(last.map(|e| os_reason(&e)).unwrap_or_else(|| "getaddrinfo returns an empty list".into())))
}

fn tls(host: &str, tcp: TcpStream) -> Result<Stream, UrlFail> {
    let conn = native_tls::TlsConnector::new().map_err(|e| UrlFail::Url(e.to_string()))?;
    match conn.connect(host, tcp) {
        Ok(s) => Ok(Stream::Tls(Box::new(s))),
        Err(native_tls::HandshakeError::Failure(e)) => Err(UrlFail::Url(e.to_string())),
        Err(native_tls::HandshakeError::WouldBlock(_)) => Err(UrlFail::Url("timed out".into())),
    }
}

fn basic(userinfo: &str) -> Option<String> {
    if userinfo.is_empty() {
        return None;
    }
    use base64::Engine;
    let decoded = percent_decode(userinfo);
    Some(format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(decoded.as_bytes())))
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

struct Head {
    status: u16,
    headers: Vec<(String, String)>,
}

fn read_head(r: &mut BufReader<Stream>) -> Result<Head, UrlFail> {
    let io = |e: std::io::Error| UrlFail::Url(os_reason(&e));
    let mut line = String::new();
    r.read_line(&mut line).map_err(io)?;
    if line.is_empty() {
        return Err(UrlFail::Other("Remote end closed connection without response".into()));
    }
    let mut parts = line.trim_end().splitn(3, ' ');
    let _version = parts.next();
    let status: u16 = parts.next().and_then(|s| s.parse().ok()).ok_or_else(|| UrlFail::Other(format!("{}", crate::pyjson::py_repr_str(line.trim_end()))))?;
    let mut headers = Vec::new();
    loop {
        let mut h = String::new();
        r.read_line(&mut h).map_err(io)?;
        let h = h.trim_end_matches(['\r', '\n']);
        if h.is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            headers.push((k.trim().to_string(), v.trim().to_string()));
        }
    }
    Ok(Head { status, headers })
}

fn header<'a>(h: &'a Head, name: &str) -> Option<&'a str> {
    h.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
}

fn read_body(r: &mut BufReader<Stream>, head: &Head, limit: usize) -> Result<Vec<u8>, UrlFail> {
    let io = |e: std::io::Error| UrlFail::Other(os_reason(&e));
    let mut out = Vec::new();
    if header(head, "transfer-encoding").is_some_and(|v| v.to_ascii_lowercase().contains("chunked")) {
        loop {
            let mut line = String::new();
            r.read_line(&mut line).map_err(io)?;
            let size = usize::from_str_radix(line.trim().split(';').next().unwrap_or("0"), 16).unwrap_or(0);
            if size == 0 {
                break;
            }
            let mut chunk = vec![0; size];
            r.read_exact(&mut chunk).map_err(io)?;
            out.extend_from_slice(&chunk);
            let mut crlf = String::new();
            r.read_line(&mut crlf).map_err(io)?;
            if out.len() > limit {
                break;
            }
        }
        out.truncate(limit);
        return Ok(out);
    }
    let length = header(head, "content-length").and_then(|v| v.parse::<usize>().ok());
    let want = length.map(|n| n.min(limit)).unwrap_or(limit);
    r.take(want as u64).read_to_end(&mut out).map_err(io)?;
    Ok(out)
}

/// 1件取る。`limit` までしか読まない(Python の `res.read(limit)`)
pub fn get(url: &str, timeout: Duration, limit: usize) -> Result<Got, UrlFail> {
    let mut current = url.to_string();
    let mut seen: Vec<String> = Vec::new();
    let proxies = proxies();
    for _ in 0..=10 {
        let u = parse(&current)?;
        let proxy = proxies.map.iter().find(|(k, _)| *k == u.scheme).map(|x| x.1.clone()).filter(|_| {
            if proxies.from_env { !bypass_env(&u.host, u.port, &proxies.no_proxy) } else { !bypass_registry(&u.host, &proxies.override_list) }
        });
        let host_header = if (u.scheme == "http" && u.port == 80) || (u.scheme == "https" && u.port == 443) { u.host.clone() } else { format!("{}:{}", u.host, u.port) };
        let mut extra = String::new();
        let stream = match &proxy {
            Some(p) => {
                let full = if has_scheme(p) { p.clone() } else { format!("http://{p}") };
                let pu = parse(&full).map_err(|_| UrlFail::Url(format!("proxy URL with no authority: {}", crate::pyjson::py_repr_str(p))))?;
                let tcp = connect(&pu.host, pu.port, timeout)?;
                let auth = basic(&pu.userinfo);
                if u.scheme == "https" {
                    let mut s = Stream::Plain(tcp);
                    let mut req = format!("CONNECT {}:{} HTTP/1.0\r\n", u.host, u.port);
                    if let Some(a) = &auth {
                        req.push_str(&format!("Proxy-Authorization: {a}\r\n"));
                    }
                    req.push_str("\r\n");
                    s.write_all(req.as_bytes()).map_err(|e| UrlFail::Url(os_reason(&e)))?;
                    let mut r = BufReader::new(s);
                    let head = read_head(&mut r)?;
                    if head.status != 200 {
                        return Err(UrlFail::Url(format!("Tunnel connection failed: {} {}", head.status, "")));
                    }
                    let Stream::Plain(tcp) = r.into_inner() else { unreachable!() };
                    tls(&u.host, tcp)?
                } else {
                    if let Some(a) = &auth {
                        extra.push_str(&format!("Proxy-Authorization: {a}\r\n"));
                    }
                    Stream::Plain(tcp)
                }
            }
            None => {
                let tcp = connect(&u.host, u.port, timeout)?;
                if u.scheme == "https" { tls(&u.host, tcp)? } else { Stream::Plain(tcp) }
            }
        };
        let target = if proxy.is_some() && u.scheme == "http" { current.split('#').next().unwrap_or(&current).to_string() } else { u.target.clone() };
        let req = format!("GET {target} HTTP/1.1\r\nAccept-Encoding: identity\r\nHost: {host_header}\r\nUser-Agent: {USER_AGENT}\r\n{extra}Connection: close\r\n\r\n");
        let mut s = stream;
        s.write_all(req.as_bytes()).map_err(|e| UrlFail::Url(os_reason(&e)))?;
        let mut r = BufReader::new(s);
        let head = read_head(&mut r)?;
        if [301, 302, 303, 307, 308].contains(&head.status) {
            let Some(loc) = header(&head, "location").or_else(|| header(&head, "uri")).map(str::to_string) else {
                return Err(UrlFail::Http(head.status));
            };
            let next = join(&current, &loc);
            let scheme = next.split("://").next().unwrap_or("").to_ascii_lowercase();
            if !["http", "https", "ftp", ""].contains(&scheme.as_str()) {
                return Err(UrlFail::Http(head.status));
            }
            seen.push(next.clone());
            if seen.iter().filter(|x| **x == next).count() >= 5 || seen.len() > 10 {
                return Err(UrlFail::Http(head.status));
            }
            current = next;
            continue;
        }
        if !(200..300).contains(&head.status) {
            return Err(UrlFail::Http(head.status));
        }
        let content_type = header(&head, "content-type").unwrap_or("").to_string();
        let body = read_body(&mut r, &head, limit)?;
        return Ok(Got { content_type, body });
    }
    Err(UrlFail::Http(302))
}

/// `urljoin(いまの URL, 移り先)`(よく使う形だけ)
fn join(base: &str, loc: &str) -> String {
    if has_scheme(loc) {
        return loc.to_string();
    }
    let (scheme, rest) = base.split_once("://").unwrap_or(("http", base));
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if let Some(l) = loc.strip_prefix("//") {
        return format!("{scheme}://{l}");
    }
    if loc.starts_with('/') {
        return format!("{scheme}://{authority}{loc}");
    }
    let path = &rest[authority.len()..];
    let path = path.split(['?', '#']).next().unwrap_or("");
    let dir = match path.rfind('/') {
        Some(i) => &path[..=i],
        None => "/",
    };
    format!("{scheme}://{authority}{dir}{loc}")
}

/// 問い合わせの部分(`a=1&b=%E3..`)。`+` は空白(Flask の `request.args` と同じ)
pub fn parse_query(q: &str) -> Vec<(String, String)> {
    let de = |s: &str| crate::spec_sheet::decode_path(&s.replace('+', " "));
    q.split('&').filter(|x| !x.is_empty()).map(|x| { let (k, v) = x.split_once('=').unwrap_or((x, "")); (de(k), de(v)) }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn プロキシの除外() {
        assert!(bypass_env("viewer.corp", 80, "corp"));
        assert!(bypass_env("a.b", 80, "*"));
        assert!(!bypass_env("viewer.corp", 80, "other"));
        assert!(glob_match("*.corp.local", &["viewer.corp.local".into()]));
        assert!(glob_match("10.*", &["10.1.2.3".into()]));
        assert!(!glob_match("10.*", &["110.1.2.3".into()]));
        assert!(bypass_registry("viewer", "<local>"));
    }

    #[test]
    fn 移り先() {
        assert_eq!(join("http://h:1/a/b?x", "/c"), "http://h:1/c");
        assert_eq!(join("http://h:1/a/b", "c"), "http://h:1/a/c");
        assert_eq!(join("http://h/a", "https://z/q"), "https://z/q");
    }
}
