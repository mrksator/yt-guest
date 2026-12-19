//! Local HTTP proxy detection.
//!
//! VPN clients on Windows (v2RayTun, v2rayN, Clash, ...) usually expose a local
//! HTTP proxy on 127.0.0.1 while the Windows *system* proxy stays disabled
//! (TUN mode). Routing yt-dlp and mpv through that local proxy helps when the
//! tunnel itself does not carry youtube.com / googlevideo.com reliably.
//!
//! Order of preference:
//!   1. `YTG_PROXY` environment variable (force a specific proxy),
//!   2. `YTG_NO_PROXY` set -> never use a proxy,
//!   3. standard proxy environment variables (HTTPS_PROXY, ALL_PROXY, ...),
//!   4. the Windows system proxy (if enabled),
//!   5. a live local HTTP proxy on one of the well-known ports.
//!
//! Every candidate is verified with a real HTTP CONNECT request so that an
//! unrelated local service listening on a proxy port is never picked up.

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

/// Well-known local HTTP proxy ports, most likely first.
const CANDIDATE_PORTS: &[u16] = &[
    10809, // v2rayN / v2RayTun (HTTP)
    7890,  // Clash
    7897,  // Clash Verge
    1081,  // v2rayN (old HTTP)
    8118,  // Privoxy
    2080,  // NekoRay / sing-box
    20171, // NekoBox
    1080,  // generic
    7891,  // Clash (alternate)
    2081,  // NekoRay (alternate)
    8889,  // generic
    8080,  // generic
];

/// Detect a usable HTTP proxy. Returns a URL such as `http://127.0.0.1:10809`.
pub fn detect() -> Option<String> {
    if env_nonempty("YTG_NO_PROXY").is_some() {
        return None;
    }
    if let Some(v) = env_nonempty("YTG_PROXY") {
        // Explicit override: use exactly this proxy (no fallback to autodetect).
        return normalize(&v);
    }
    for key in [
        "HTTPS_PROXY",
        "https_proxy",
        "ALL_PROXY",
        "all_proxy",
        "HTTP_PROXY",
        "http_proxy",
    ] {
        if let Some(v) = env_nonempty(key) {
            if let Some(p) = normalize(&v) {
                if alive(&p, 1200) {
                    return Some(p);
                }
            }
        }
    }
    if let Some(p) = system_proxy() {
        if alive(&p, 1200) {
            return Some(p);
        }
    }
    for &port in CANDIDATE_PORTS {
        let p = format!("http://127.0.0.1:{port}");
        if alive(&p, 900) {
            return Some(p);
        }
    }
    None
}

/// `http://127.0.0.1:10809` -> `127.0.0.1:10809` for compact display.
pub fn short(proxy: &str) -> &str {
    proxy.strip_prefix("http://").unwrap_or(proxy)
}

fn env_nonempty(key: &str) -> Option<String> {
    let v = std::env::var(key).ok()?;
    let v = v.trim();
    if v.is_empty() {
        None
    } else {
        Some(v.to_string())
    }
}

/// Accept `host:port` or `http://host:port/`; reject SOCKS and HTTPS proxies
/// (mpv's `--http-proxy` only speaks plain HTTP proxies).
fn normalize(raw: &str) -> Option<String> {
    let s = raw.trim();
    let lower = s.to_ascii_lowercase();
    if lower.starts_with("socks") || lower.starts_with("https://") {
        return None;
    }
    let s = s.strip_prefix("http://").or_else(|| s.strip_prefix("HTTP://")).unwrap_or(s);
    let hostport = s.split('/').next()?.trim();
    let (host, port) = hostport.rsplit_once(':')?;
    let port: u16 = port.trim().parse().ok()?;
    if host.is_empty() || port == 0 {
        return None;
    }
    Some(format!("http://{host}:{port}"))
}

/// True if an HTTP proxy answers at `proxy` and accepts CONNECT tunnels.
fn alive(proxy: &str, timeout_ms: u64) -> bool {
    let Some(p) = normalize(proxy) else { return false };
    let rest = p.strip_prefix("http://").unwrap_or(&p);
    let Some((host, port)) = rest.rsplit_once(':') else { return false };
    let Ok(port) = port.parse::<u16>() else { return false };
    let Ok(addrs) = (host, port).to_socket_addrs() else { return false };
    let timeout = Duration::from_millis(timeout_ms);
    for addr in addrs {
        let Ok(mut s) = TcpStream::connect_timeout(&addr, timeout) else { continue };
        let _ = s.set_read_timeout(Some(timeout));
        let _ = s.set_write_timeout(Some(timeout));
        let req = "CONNECT www.google.com:443 HTTP/1.1\r\nHost: www.google.com:443\r\n\r\n";
        if s.write_all(req.as_bytes()).is_err() {
            continue;
        }
        let mut buf = [0u8; 128];
        let Ok(n) = s.read(&mut buf) else { continue };
        let head = String::from_utf8_lossy(&buf[..n]);
        let mut parts = head.split_whitespace();
        let version = parts.next().unwrap_or("");
        let status = parts.next().unwrap_or("");
        if version.starts_with("HTTP/1.") && status == "200" {
            return true;
        }
    }
    false
}

#[cfg(windows)]
fn system_proxy() -> Option<String> {
    use windows_sys::Win32::System::Registry::{
        RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RRF_RT_REG_SZ,
    };

    const KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings";

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    let key = wide(KEY);
    let val_enable = wide("ProxyEnable");
    let val_server = wide("ProxyServer");
    unsafe {
        let mut enable: u32 = 0;
        let mut sz: u32 = std::mem::size_of::<u32>() as u32;
        let rc = RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            val_enable.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            &mut enable as *mut u32 as *mut core::ffi::c_void,
            &mut sz,
        );
        if rc != 0 || enable == 0 {
            return None;
        }

        let mut buf = [0u16; 512];
        let mut sz: u32 = (buf.len() * std::mem::size_of::<u16>()) as u32;
        let rc = RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            val_server.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buf.as_mut_ptr() as *mut core::ffi::c_void,
            &mut sz,
        );
        if rc != 0 {
            return None;
        }
        let len = (sz as usize / 2).min(buf.len());
        let raw = String::from_utf16_lossy(&buf[..len]);
        let raw = raw.trim_end_matches('\0').trim();
        if raw.is_empty() {
            return None;
        }

        // Either "host:port" or per-protocol "http=host:port;https=host:port;socks=..."
        let mut pick: Option<&str> = None;
        for part in raw.split(';') {
            let part = part.trim();
            if let Some((k, v)) = part.split_once('=') {
                if k.eq_ignore_ascii_case("https") {
                    pick = Some(v);
                    break;
                }
                if k.eq_ignore_ascii_case("http") && pick.is_none() {
                    pick = Some(v);
                }
            } else if pick.is_none() {
                pick = Some(part);
            }
        }
        pick.and_then(normalize)
    }
}

#[cfg(not(windows))]
fn system_proxy() -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_proxy_urls() {
        assert_eq!(
            normalize("http://127.0.0.1:10809/").as_deref(),
            Some("http://127.0.0.1:10809")
        );
        assert_eq!(
            normalize("127.0.0.1:7890").as_deref(),
            Some("http://127.0.0.1:7890")
        );
        assert_eq!(normalize("socks5://127.0.0.1:10808"), None);
        assert_eq!(normalize("https://proxy.example:8443"), None);
        assert_eq!(normalize("not a proxy"), None);
        assert_eq!(short("http://127.0.0.1:10809"), "127.0.0.1:10809");
    }

    #[test]
    fn rejects_closed_port() {
        // Port 1 on localhost is never a proxy.
        assert!(!alive("http://127.0.0.1:1", 200));
    }

    #[test]
    fn detect_returns_well_formed_url() {
        let d = detect();
        eprintln!("detected proxy: {d:?}");
        if let Some(p) = &d {
            assert!(p.starts_with("http://"), "{p}");
            assert!(alive(p, 1000), "{p}");
        }
    }
}
