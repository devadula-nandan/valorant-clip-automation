//! Minimal HTTPS client on WinHTTP (built into Windows: system TLS, certificates and proxy settings).
use windows::{
    core::{HSTRING, PCWSTR},
    Win32::Networking::WinHttp::*,
};

pub struct Resp { pub status: u32, headers: String, pub body: Vec<u8> }

impl Resp {
    pub fn header(&self, name: &str) -> Option<String> {
        self.headers.lines().find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.trim().eq_ignore_ascii_case(name).then(|| v.trim().to_string())
        })
    }
    pub fn text(&self) -> String { String::from_utf8_lossy(&self.body).into_owned() }
    pub fn json(&self) -> serde_json::Value { serde_json::from_slice(&self.body).unwrap_or_default() }
}

struct H(*mut core::ffi::c_void);
impl Drop for H {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { let _ = WinHttpCloseHandle(self.0); }
        }
    }
}

fn check(h: *mut core::ffi::c_void, what: &str) -> Result<H, String> {
    if h.is_null() { Err(format!("{what}: {}", windows::core::Error::from_win32())) } else { Ok(H(h)) }
}

/// One HTTPS request. Never follows redirects (the upload protocol uses 308). Err only for network
/// failures; any HTTP status comes back as Ok.
pub fn request(method: &str, url: &str, headers: &[(&str, String)], body: &[u8], timeout_s: i32) -> Result<Resp, String> {
    let rest = url.strip_prefix("https://").ok_or("https only")?;
    let (hostport, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let (host, port) = match hostport.split_once(':') {
        Some((h, p)) => (h, p.parse().map_err(|_| "bad port")?),
        None => (hostport, 443u16),
    };
    let path = if path.is_empty() { "/" } else { path };
    unsafe {
        let ses = check(WinHttpOpen(&HSTRING::from("ValorantClipper/2"), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                                    PCWSTR::null(), PCWSTR::null(), 0), "WinHttpOpen")?;
        let ms = timeout_s * 1000;
        let _ = WinHttpSetTimeouts(ses.0, ms, ms, ms, ms);
        let con = check(WinHttpConnect(ses.0, &HSTRING::from(host), port, 0), "connect")?;
        let req = check(WinHttpOpenRequest(con.0, &HSTRING::from(method), &HSTRING::from(path), PCWSTR::null(),
                                           PCWSTR::null(), std::ptr::null(), WINHTTP_FLAG_SECURE), "request")?;
        let never = WINHTTP_OPTION_REDIRECT_POLICY_NEVER.to_le_bytes();
        let _ = WinHttpSetOption(Some(req.0), WINHTTP_OPTION_REDIRECT_POLICY, Some(&never));
        let hdr: Vec<u16> = headers.iter().map(|(k, v)| format!("{k}: {v}\r\n")).collect::<String>().encode_utf16().collect();
        WinHttpSendRequest(req.0, if hdr.is_empty() { None } else { Some(&hdr) },
                           if body.is_empty() { None } else { Some(body.as_ptr() as _) }, body.len() as u32, body.len() as u32, 0)
            .map_err(|e| format!("send: {e}"))?;
        WinHttpReceiveResponse(req.0, std::ptr::null_mut()).map_err(|e| format!("receive: {e}"))?;
        let (mut status, mut n) = (0u32, 4u32);
        WinHttpQueryHeaders(req.0, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, PCWSTR::null(),
                            Some(&mut status as *mut u32 as _), &mut n, std::ptr::null_mut()).map_err(|e| format!("status: {e}"))?;
        let mut len = 0u32;
        let _ = WinHttpQueryHeaders(req.0, WINHTTP_QUERY_RAW_HEADERS_CRLF, PCWSTR::null(), None, &mut len, std::ptr::null_mut());
        let mut hb = vec![0u16; len as usize / 2 + 1];
        let headers = match WinHttpQueryHeaders(req.0, WINHTTP_QUERY_RAW_HEADERS_CRLF, PCWSTR::null(), Some(hb.as_mut_ptr() as _), &mut len, std::ptr::null_mut()) {
            Ok(()) => String::from_utf16_lossy(&hb[..len as usize / 2]),
            Err(_) => String::new(),
        };
        let mut body = Vec::new();
        loop {
            let mut avail = 0u32;
            WinHttpQueryDataAvailable(req.0, &mut avail).map_err(|e| format!("read: {e}"))?;
            if avail == 0 {
                break;
            }
            let at = body.len();
            body.resize(at + avail as usize, 0);
            let mut got = 0u32;
            WinHttpReadData(req.0, body[at..].as_mut_ptr() as _, avail, &mut got).map_err(|e| format!("read: {e}"))?;
            body.truncate(at + got as usize);
        }
        Ok(Resp { status, headers, body })
    }
}

pub fn urlencode(s: &str) -> String {
    s.bytes().map(|b| match b {
        b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
        _ => format!("%{b:02X}"),
    }).collect()
}

pub fn urldecode(s: &str) -> String {
    let b = s.as_bytes();
    let (mut out, mut i) = (Vec::new(), 0);
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() => {
                match std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok()).ok_or(()) {
                    Ok(v) => { out.push(v); i += 2; }
                    Err(_) => out.push(b'%'),
                }
            }
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn form(fields: &[(&str, &str)]) -> Vec<u8> {
    fields.iter().map(|(k, v)| format!("{}={}", urlencode(k), urlencode(v))).collect::<Vec<_>>().join("&").into_bytes()
}

pub fn selftest() {
    assert_eq!(urlencode("a b/c"), "a%20b%2Fc");
    assert_eq!(urldecode("4%2F0A%2bx+y"), "4/0A+x y");
    assert_eq!(urldecode("bad%2"), "bad%2");
}

#[cfg(test)]
#[test]
fn http() { selftest() }
