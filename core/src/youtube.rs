//! YouTube: installed-app OAuth (loopback redirect + PKCE) and resumable uploads.
//! The OAuth client is read at run time from client_secret.json next to the exe (not in the repo);
//! the refresh token lives in %APPDATA%\ValorantClipper\youtube_token.json.
use crate::{settings::data_dir, sys};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File}, io::{Read, Seek, SeekFrom, Write}, net::TcpListener, path::{Path, PathBuf}, time::{Duration, Instant},
};

const SCOPE: &str = "https://www.googleapis.com/auth/youtube";
const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const API: &str = "https://www.googleapis.com/youtube/v3";
const CHUNK: usize = 8 << 20;

fn token_path() -> PathBuf { data_dir().join("youtube_token.json") }
pub fn connected() -> bool { token_path().exists() }
pub fn disconnect() { let _ = fs::remove_file(token_path()); }

fn client() -> Result<(String, String), String> {
    let p = std::env::current_exe().map_err(|e| e.to_string())?.with_file_name("client_secret.json");
    let v: Value = serde_json::from_slice(&fs::read(&p).map_err(|_| "client_secret.json is missing next to the app".to_string())?)
        .map_err(|e| e.to_string())?;
    let d = v.get("installed").or_else(|| v.get("web")).cloned().unwrap_or_default();
    Ok((d["client_id"].as_str().unwrap_or_default().into(), d["client_secret"].as_str().unwrap_or_default().into()))
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder().http_status_as_error(false).max_redirects(0).timeout_global(Some(Duration::from_secs(120))).build().into()
}

fn random(n: usize) -> Vec<u8> { let mut b = vec![0u8; n]; let _ = getrandom::fill(&mut b); b }

fn enc(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

fn dec(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' if i + 2 < b.len() => { out.push(u8::from_str_radix(&s[i + 1..i + 3], 16).unwrap_or(b'?')); i += 3; }
            b'+' => { out.push(b' '); i += 1; }
            c => { out.push(c); i += 1; }
        }
    }
    String::from_utf8_lossy(&out).into()
}

/// Opens the browser for consent and waits (up to 5 min) for Google to redirect back.
pub fn connect() -> Result<(), String> {
    let (cid, csec) = client()?;
    let verifier = B64.encode(random(48));
    let challenge = B64.encode(Sha256::digest(verifier.as_bytes()));
    let state = B64.encode(random(12));
    let srv = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    srv.set_nonblocking(true).map_err(|e| e.to_string())?;
    let redirect = format!("http://127.0.0.1:{}", srv.local_addr().map_err(|e| e.to_string())?.port());
    let url = format!("https://accounts.google.com/o/oauth2/v2/auth?client_id={}&redirect_uri={}&response_type=code&scope={}\
                       &access_type=offline&prompt=consent&state={state}&code_challenge={challenge}&code_challenge_method=S256",
                      enc(&cid), enc(&redirect), enc(SCOPE));
    sys::open(&url);
    let end = Instant::now() + Duration::from_secs(300);
    let mut got: Option<Result<String, String>> = None;
    while got.is_none() && Instant::now() < end {
        let Ok((mut s, _)) = srv.accept() else { std::thread::sleep(Duration::from_millis(100)); continue };
        let _ = s.set_nonblocking(false);
        let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
        let mut buf = [0u8; 8192];
        let n = s.read(&mut buf).unwrap_or(0);
        let req = String::from_utf8_lossy(&buf[..n]);
        let query = req.split_whitespace().nth(1).and_then(|p| p.split_once('?')).map(|x| x.1).unwrap_or("");
        let get = |k: &str| query.split('&').filter_map(|kv| kv.split_once('=')).find(|x| x.0 == k).map(|x| dec(x.1));
        if get("state").as_deref() == Some(state.as_str()) {
            got = get("code").map(Ok).or_else(|| get("error").map(Err));
        }
        let _ = s.write_all("HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nConnection: close\r\n\r\n\
            <h2 style='font-family:Segoe UI'>Valorant Clipper is connected to YouTube. You can close this tab.</h2>".as_bytes());
    }
    let code = got.unwrap_or_else(|| Err("sign-in timed out".into()))?;
    let mut r = agent().post(TOKEN_URL).send_form([("code", code.as_str()), ("client_id", &cid), ("client_secret", &csec),
        ("redirect_uri", &redirect), ("grant_type", "authorization_code"), ("code_verifier", &verifier)]).map_err(|e| e.to_string())?;
    let v: Value = r.body_mut().read_json().map_err(|e| e.to_string())?;
    let refresh = v["refresh_token"].as_str().ok_or(format!("sign-in failed: {v}"))?;
    crate::settings::write_atomic(&token_path(), json!({ "refresh_token": refresh }).to_string()).map_err(|e| e.to_string())
}

pub enum Error { /// Sign-in or quota problem: retrying won't help.
    Fatal(String), Retry(String) }
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result { match self { Error::Fatal(s) | Error::Retry(s) => f.write_str(s) } }
}
fn retry(e: impl ToString) -> Error { Error::Retry(e.to_string()) }

pub struct Uploader { agent: ureq::Agent, cid: String, csec: String, refresh: String, access: String, expiry: Instant }

impl Uploader {
    pub fn new() -> Result<Uploader, Error> {
        let (cid, csec) = client().map_err(Error::Fatal)?;
        let refresh = fs::read(token_path()).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            .and_then(|v| v["refresh_token"].as_str().map(String::from))
            .ok_or_else(|| Error::Fatal("YouTube is not connected".into()))?;
        Ok(Uploader { agent: agent(), cid, csec, refresh, access: String::new(), expiry: Instant::now() })
    }

    fn token(&mut self) -> Result<String, Error> {
        if self.access.is_empty() || Instant::now() + Duration::from_secs(60) > self.expiry {
            let mut r = self.agent.post(TOKEN_URL).send_form([("client_id", self.cid.as_str()), ("client_secret", &self.csec),
                ("refresh_token", &self.refresh), ("grant_type", "refresh_token")]).map_err(retry)?;
            if matches!(r.status().as_u16(), 400 | 401) { return Err(Error::Fatal("YouTube sign-in expired: connect again".into())); }
            let v: Value = r.body_mut().read_json().map_err(retry)?;
            self.access = v["access_token"].as_str().unwrap_or_default().into();
            self.expiry = Instant::now() + Duration::from_secs(v["expires_in"].as_u64().unwrap_or(3600));
        }
        Ok(format!("Bearer {}", self.access))
    }

    /// Uploads a video; returns its id. `progress` gets 0..1.
    pub fn upload(&mut self, file: &Path, title: &str, description: &str, privacy: &str, progress: &dyn Fn(f64)) -> Result<String, Error> {
        let total = fs::metadata(file).map_err(|e| Error::Fatal(e.to_string()))?.len();
        let meta = json!({
            "snippet": { "title": title, "description": description, "categoryId": "20", "tags": ["VALORANT", "highlights"] },
            "status": { "privacyStatus": privacy, "selfDeclaredMadeForKids": false },
        });
        let auth = self.token()?;
        let r = self.agent.post(format!("https://www.googleapis.com/upload/youtube/v3/videos?uploadType=resumable&part=snippet,status"))
            .header("Authorization", &auth).header("X-Upload-Content-Type", "video/mp4")
            .header("X-Upload-Content-Length", &total.to_string()).send_json(&meta).map_err(retry)?;
        if r.status().as_u16() == 403 { return Err(Error::Fatal("YouTube refused the upload (quota or channel)".into())); }
        let session = r.headers().get("location").and_then(|v| v.to_str().ok()).map(String::from)
            .ok_or_else(|| Error::Retry(format!("upload not started (HTTP {})", r.status())))?;

        let mut f = File::open(file).map_err(|e| Error::Fatal(e.to_string()))?;
        let mut sent = 0u64;
        let mut failures = 0;
        let mut buf = vec![0u8; CHUNK];
        loop {
            f.seek(SeekFrom::Start(sent)).map_err(|e| Error::Fatal(e.to_string()))?;
            let n = f.read(&mut buf).map_err(|e| Error::Fatal(e.to_string()))?;
            let range = if n == 0 { format!("bytes */{total}") } else { format!("bytes {sent}-{}/{total}", sent + n as u64 - 1) };
            let auth = self.token()?;
            match self.agent.put(&session).header("Authorization", &auth).header("Content-Range", &range).send(&buf[..n]) {
                Ok(mut r) => match r.status().as_u16() {
                    200 | 201 => {
                        progress(1.0);
                        let v: Value = r.body_mut().read_json().map_err(retry)?;
                        return v["id"].as_str().map(String::from).ok_or_else(|| Error::Retry("no video id".into()));
                    }
                    308 => {
                        sent = r.headers().get("range").and_then(|v| v.to_str().ok())
                            .and_then(|v| v.rsplit('-').next()?.parse::<u64>().ok()).map(|e| e + 1).unwrap_or(0);
                        failures = 0;
                        progress(sent as f64 / total as f64);
                    }
                    404 | 410 => return Err(Error::Retry("upload session expired".into())),
                    s => { failures += 1; if failures > 8 { return Err(Error::Retry(format!("HTTP {s}"))); } backoff(failures); }
                },
                Err(e) => {
                    failures += 1;
                    if failures > 8 { return Err(retry(e)); }
                    backoff(failures);
                    // ask how much arrived, then continue from there
                    let auth = self.token()?;
                    if let Ok(r) = self.agent.put(&session).header("Authorization", &auth)
                        .header("Content-Range", &format!("bytes */{total}")).send_empty() {
                        sent = r.headers().get("range").and_then(|v| v.to_str().ok())
                            .and_then(|v| v.rsplit('-').next()?.parse::<u64>().ok()).map(|e| e + 1).unwrap_or(0);
                    }
                }
            }
        }
    }

    /// Adds the video to the playlist with this title, creating it when missing.
    pub fn add_to_playlist(&mut self, video: &str, playlist: &str) -> Result<(), Error> {
        if playlist.trim().is_empty() { return Ok(()); }
        let auth = self.token()?;
        let mut r = self.agent.get(format!("{API}/playlists?part=snippet&mine=true&maxResults=50")).header("Authorization", &auth)
            .call().map_err(retry)?;
        let v: Value = r.body_mut().read_json().map_err(retry)?;
        let found = v["items"].as_array().into_iter().flatten()
            .find(|p| p["snippet"]["title"].as_str() == Some(playlist)).and_then(|p| p["id"].as_str().map(String::from));
        let id = match found {
            Some(id) => id,
            None => {
                let mut r = self.agent.post(format!("{API}/playlists?part=snippet,status")).header("Authorization", &auth)
                    .send_json(json!({ "snippet": { "title": playlist }, "status": { "privacyStatus": "private" } })).map_err(retry)?;
                let v: Value = r.body_mut().read_json().map_err(retry)?;
                v["id"].as_str().map(String::from).ok_or_else(|| Error::Retry("playlist not created".into()))?
            }
        };
        self.agent.post(format!("{API}/playlistItems?part=snippet")).header("Authorization", &auth)
            .send_json(json!({ "snippet": { "playlistId": id, "resourceId": { "kind": "youtube#video", "videoId": video } } }))
            .map_err(retry)?;
        Ok(())
    }
}

fn backoff(n: u32) { std::thread::sleep(Duration::from_secs((2u64 << n.min(5)).min(60))); }

/// "Valorant Highlights 14 Dec 2026 (2)": numbered per day, counter in upload_count.txt.
pub fn next_title() -> String {
    let t = sys::local_time();
    let day = format!("{:04}-{:02}-{:02}", t.year, t.month, t.day);
    let p = data_dir().join("upload_count.txt");
    let prev = fs::read_to_string(&p).unwrap_or_default();
    let n = match prev.split_once(' ') { Some((d, n)) if d == day => n.trim().parse::<u32>().unwrap_or(0) + 1, _ => 1 };
    let _ = fs::write(&p, format!("{day} {n}"));
    format!("Valorant Highlights {:02} {} {} ({n})", t.day, t.month_name(), t.year)
}

#[cfg(test)]
mod tests {
    /// YouTube acknowledges each chunk with "308 Resume Incomplete" and no Location header;
    /// the agent must hand that back as a response, not fail it as a broken redirect.
    #[test]
    fn chunk_ack_308_is_a_response() {
        use std::io::{Read, Write};
        let srv = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/up", srv.local_addr().unwrap());
        std::thread::spawn(move || {
            let (mut c, _) = srv.accept().unwrap();
            let mut b = [0u8; 4096];
            let _ = c.read(&mut b);
            let _ = c.write_all(b"HTTP/1.1 308 Resume Incomplete\r\nRange: bytes=0-99\r\nContent-Length: 0\r\n\r\n");
        });
        let r = super::agent().put(&url).send(&[0u8; 100][..]).expect("308 must not be an error");
        assert_eq!(r.status().as_u16(), 308);
        assert_eq!(r.headers().get("range").unwrap(), "bytes=0-99");
    }
}
