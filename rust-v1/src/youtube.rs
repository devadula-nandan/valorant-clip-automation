//! YouTube upload on WinHTTP. OAuth: installed-app loopback flow with PKCE (Windows CNG for the
//! random verifier and SHA-256); the refresh token is kept in %APPDATA% (same file as before).
//! Upload: resumable, 8 MB chunks; after a network error it asks the server how much arrived and
//! continues from there.
use crate::{http, settings::data_dir, winsys};
use serde_json::{json, Value};
use std::{
    fs, io::{Read, Seek, SeekFrom, Write}, net::TcpListener, path::{Path, PathBuf}, time::{Duration, Instant},
};
use windows::Win32::Security::Cryptography::*;

const SECRET: &str = include_str!("../vendor/client_secret.json");
const SCOPE: &str = "https://www.googleapis.com/auth/youtube";
const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const CHUNK: usize = 8 << 20;

/// Errors that retrying won't fix (sign-in expired, quota, refused).
#[derive(Debug)]
pub enum YtError { Fatal(String), Retry(String) }
impl std::fmt::Display for YtError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self { YtError::Fatal(s) | YtError::Retry(s) => f.write_str(s) }
    }
}
type R<T> = Result<T, YtError>;
fn retry(e: String) -> YtError { YtError::Retry(e) }

fn token_path() -> PathBuf { data_dir().join("youtube_token.json") }

fn client() -> (String, String) {
    let v: Value = serde_json::from_str(SECRET).unwrap_or_default();
    let d = v.get("installed").or_else(|| v.get("web")).cloned().unwrap_or_default();
    (d["client_id"].as_str().unwrap_or_default().into(), d["client_secret"].as_str().unwrap_or_default().into())
}

pub fn connected() -> bool { token_path().exists() }

pub fn disconnect() { let _ = fs::remove_file(token_path()); }

fn b64url(data: &[u8]) -> String {
    const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut s = String::new();
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..=c.len() {
            s.push(A[(n >> (18 - 6 * i) & 63) as usize] as char);
        }
    }
    s
}

fn random(n: usize) -> Vec<u8> {
    let mut b = vec![0u8; n];
    unsafe { let _ = BCryptGenRandom(None, &mut b, BCRYPT_USE_SYSTEM_PREFERRED_RNG); }
    b
}

fn sha256(data: &[u8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    unsafe { let _ = BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, data, &mut out); }
    out
}

fn post_form(fields: &[(&str, &str)]) -> Result<http::Resp, String> {
    http::request("POST", TOKEN_URL, &[("Content-Type", "application/x-www-form-urlencoded".into())], &http::form(fields), 30)
}

/// Opens the browser for consent; blocks until the user finishes (or 5 min pass).
pub fn connect() -> Result<(), String> {
    let (cid, csec) = client();
    let verifier = b64url(&random(48));
    let challenge = b64url(&sha256(verifier.as_bytes()));
    let state = b64url(&random(12));
    let srv = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    srv.set_nonblocking(true).map_err(|e| e.to_string())?;
    let redirect = format!("http://127.0.0.1:{}", srv.local_addr().unwrap().port());
    let url = format!("https://accounts.google.com/o/oauth2/v2/auth?{}", String::from_utf8(http::form(&[
        ("client_id", &cid), ("redirect_uri", &redirect), ("response_type", "code"), ("scope", SCOPE),
        ("access_type", "offline"), ("prompt", "consent"), ("state", &state),
        ("code_challenge", &challenge), ("code_challenge_method", "S256")])).unwrap());
    winsys::shell_open(&url);
    let end = Instant::now() + Duration::from_secs(300);
    let mut got: Option<Result<String, String>> = None;
    while got.is_none() && Instant::now() < end {
        let Ok((mut s, _)) = srv.accept() else {
            std::thread::sleep(Duration::from_millis(100));
            continue;
        };
        let _ = s.set_nonblocking(false);
        let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
        let mut buf = [0u8; 8192];
        let n = s.read(&mut buf).unwrap_or(0);
        let req = String::from_utf8_lossy(&buf[..n]);
        let path = req.split_whitespace().nth(1).unwrap_or("");
        let q: Vec<(String, String)> = path.split_once('?').map(|x| x.1).unwrap_or("").split('&')
            .filter_map(|kv| kv.split_once('=')).map(|(k, v)| (k.into(), http::urldecode(v))).collect();
        let get = |k: &str| q.iter().find(|x| x.0 == k).map(|x| x.1.clone());
        if get("state").as_deref() == Some(state.as_str()) {
            got = get("code").map(Ok).or_else(|| get("error").map(Err));
        }
        let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nConnection: close\r\n\r\n\
            <h2 style='font-family:Segoe UI'>Valorant Clipper is connected to YouTube. You can close this tab.</h2>");
    }
    let code = got.unwrap_or_else(|| Err("sign-in timed out".into()))?;
    let r = post_form(&[("code", &code), ("client_id", &cid), ("client_secret", &csec), ("redirect_uri", &redirect),
                        ("grant_type", "authorization_code"), ("code_verifier", &verifier)])?;
    let refresh = r.json()["refresh_token"].as_str().map(String::from).ok_or(format!("sign-in failed: {}", r.text()))?;
    fs::create_dir_all(data_dir()).map_err(|e| e.to_string())?;
    fs::write(token_path(), json!({"refresh_token": refresh}).to_string()).map_err(|e| e.to_string())
}

pub struct Uploader { cid: String, csec: String, refresh: String, access: String, expiry: Instant, log: Box<dyn Fn(String) + Send> }

impl Uploader {
    pub fn new(log: Box<dyn Fn(String) + Send>) -> R<Self> {
        let (cid, csec) = client();
        let refresh = fs::read(token_path()).ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            .and_then(|v| v["refresh_token"].as_str().map(String::from))
            .ok_or_else(|| YtError::Fatal("YouTube is not connected (use Connect YouTube)".into()))?;
        Ok(Uploader { cid, csec, refresh, access: String::new(), expiry: Instant::now(), log })
    }

    fn token(&mut self) -> R<String> {
        if self.access.is_empty() || Instant::now() + Duration::from_secs(60) > self.expiry {
            let r = post_form(&[("client_id", &self.cid), ("client_secret", &self.csec), ("refresh_token", &self.refresh),
                                ("grant_type", "refresh_token")]).map_err(retry)?;
            if r.status == 400 || r.status == 401 {
                return Err(YtError::Fatal("YouTube sign-in expired; press Connect YouTube again".into()));
            }
            let v = r.json();
            self.access = v["access_token"].as_str().ok_or_else(|| retry(format!("token refresh failed ({})", r.status)))?.into();
            self.expiry = Instant::now() + Duration::from_secs(v["expires_in"].as_u64().unwrap_or(3600));
        }
        Ok(self.access.clone())
    }

    fn api(&mut self, method: &str, url: &str, body: Option<Value>) -> R<Value> {
        let auth = format!("Bearer {}", self.token()?);
        let b = body.map(|b| b.to_string().into_bytes()).unwrap_or_default();
        let r = http::request(method, url, &[("Authorization", auth), ("Content-Type", "application/json; charset=UTF-8".into())], &b, 60)
            .map_err(retry)?;
        if r.status >= 300 {
            let t = r.text();
            return Err(YtError::Fatal(format!("YouTube API {}: {}", r.status, &t[..t.len().min(300)])));
        }
        Ok(r.json())
    }

    /// Returns the video id.
    pub fn upload(&mut self, path: &Path, title: &str, description: &str, privacy: &str, progress: &dyn Fn(f64)) -> R<String> {
        let size = fs::metadata(path).map_err(|e| YtError::Fatal(e.to_string()))?.len();
        let meta = json!({"snippet": {"title": title.chars().take(100).collect::<String>(), "description": description, "categoryId": "20"},
                          "status": {"privacyStatus": privacy, "selfDeclaredMadeForKids": false}});
        let r = http::request("POST", "https://www.googleapis.com/upload/youtube/v3/videos?uploadType=resumable&part=snippet,status",
            &[("Authorization", format!("Bearer {}", self.token()?)), ("Content-Type", "application/json; charset=UTF-8".into()),
              ("X-Upload-Content-Length", size.to_string()), ("X-Upload-Content-Type", "video/mp4".into())],
            meta.to_string().as_bytes(), 60).map_err(retry)?;
        if r.status >= 300 {
            let t = r.text();
            if t.contains("uploadLimitExceeded") || t.contains("quotaExceeded") {
                return Err(YtError::Fatal("YouTube daily upload limit reached; try again tomorrow".into()));
            }
            return Err(if r.status >= 500 { retry(format!("YouTube error {}", r.status)) }
                       else { YtError::Fatal(format!("YouTube refused the upload ({}): {}", r.status, &t[..t.len().min(200)])) });
        }
        let session = r.header("Location").ok_or_else(|| retry("no upload session".into()))?;
        let mut f = fs::File::open(path).map_err(|e| YtError::Fatal(e.to_string()))?;
        let (mut sent, mut failures) = (0u64, 0u32);
        let mut chunk = vec![0u8; CHUNK];
        loop {
            f.seek(SeekFrom::Start(sent)).map_err(|e| YtError::Fatal(e.to_string()))?;
            let mut n = 0;
            while n < CHUNK {
                match f.read(&mut chunk[n..]) {
                    Ok(0) => break,
                    Ok(k) => n += k,
                    Err(e) => return Err(YtError::Fatal(e.to_string())),
                }
            }
            let range = if n == 0 { format!("bytes */{size}") } else { format!("bytes {}-{}/{}", sent, sent + n as u64 - 1, size) };
            let err = match http::request("PUT", &session, &[("Authorization", format!("Bearer {}", self.token()?)), ("Content-Range", range)],
                                          &chunk[..n], 120) {
                Ok(r) if r.status == 200 || r.status == 201 => {
                    progress(1.0);
                    return r.json()["id"].as_str().map(String::from).ok_or_else(|| YtError::Fatal("upload finished without an id".into()));
                }
                Ok(r) if r.status == 308 => {
                    sent = r.header("Range").and_then(|v| v.rsplit('-').next()?.parse::<u64>().ok()).map(|e| e + 1).unwrap_or(0);
                    failures = 0;
                    progress(sent as f64 / size as f64);
                    continue;
                }
                Ok(r) if r.status < 500 && r.status != 429 => {
                    let t = r.text();
                    return Err(YtError::Fatal(format!("Upload failed ({}): {}", r.status, &t[..t.len().min(200)])));
                }
                Ok(r) => format!("server error {}", r.status),
                Err(e) => e,
            };
            failures += 1;
            if failures > 8 {
                return Err(YtError::Fatal(format!("Upload kept failing ({err})")));
            }
            let wait = 60.min(1u64 << failures);
            (self.log)(format!("Upload interrupted ({err}); resuming in {wait}s"));
            std::thread::sleep(Duration::from_secs(wait));
            sent = self.resume_point(&session, size);
        }
    }

    fn resume_point(&mut self, session: &str, size: u64) -> u64 {
        let Ok(tok) = self.token() else { return 0 };
        match http::request("PUT", session, &[("Authorization", format!("Bearer {tok}")), ("Content-Range", format!("bytes */{size}"))], &[], 60) {
            Ok(r) if r.status == 308 => r.header("Range").and_then(|v| v.rsplit('-').next()?.parse::<u64>().ok()).map(|e| e + 1).unwrap_or(0),
            _ => 0,
        }
    }

    pub fn add_to_playlist(&mut self, video_id: &str, title: &str) -> R<()> {
        let mut page = String::new();
        let mut pid;
        loop {
            let r = self.api("GET", &format!("https://www.googleapis.com/youtube/v3/playlists?part=snippet&mine=true&maxResults=50{page}"), None)?;
            pid = r["items"].as_array().into_iter().flatten()
                .find(|p| p["snippet"]["title"].as_str() == Some(title)).and_then(|p| p["id"].as_str().map(String::from));
            match r["nextPageToken"].as_str() {
                Some(t) if pid.is_none() => page = format!("&pageToken={t}"),
                _ => break,
            }
        }
        let pid = match pid {
            Some(p) => p,
            None => self.api("POST", "https://www.googleapis.com/youtube/v3/playlists?part=snippet,status",
                             Some(json!({"snippet": {"title": title, "description": "Valorant highlights"}, "status": {"privacyStatus": "public"}})))?
                ["id"].as_str().unwrap_or_default().to_string(),
        };
        self.api("POST", "https://www.googleapis.com/youtube/v3/playlistItems?part=snippet",
                 Some(json!({"snippet": {"playlistId": pid, "resourceId": {"kind": "youtube#video", "videoId": video_id}}})))?;
        Ok(())
    }
}

pub fn selftest() {
    assert_eq!(b64url(b"hello"), "aGVsbG8");
    assert_eq!(b64url(&sha256(b"abc"))[..10], *"ungWv48Bz-");
    assert_eq!(random(16).len(), 16);
    assert!(!client().0.is_empty());
}

#[cfg(test)]
#[test]
fn youtube() { selftest() }
