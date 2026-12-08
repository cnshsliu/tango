//! Grok login: the public PKCE flow of `auth.x.ai`, written to `~/.grok/auth.json` in the
//! shape the Grok CLI reads — so a harness login and the CLI share one session. Model specs of
//! provider `xai` fall back to this session when their own key is not set.
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

pub const ISSUER: &str = "https://auth.x.ai";
pub const CLIENT_ID: &str = "b1a00492-073a-47ea-816f-4c329264a828";
pub const SCOPE: &str = "openid profile email offline_access grok-cli:access api:access conversations:read conversations:write workspaces:read workspaces:write";
const T: std::time::Duration = std::time::Duration::from_secs(30);

pub fn auth_file() -> std::path::PathBuf {
    crate::paths::home_dir().join(".grok").join("auth.json")
}
fn lock_file() -> std::path::PathBuf {
    crate::paths::home_dir()
        .join(".grok")
        .join("auth.json.lock")
}

fn b64url(data: &[u8], pad: bool) -> String {
    const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16
            | (c.get(1).copied().unwrap_or(0) as u32) << 8
            | c.get(2).copied().unwrap_or(0) as u32;
        out.push(A[(n >> 18 & 63) as usize] as char);
        out.push(A[(n >> 12 & 63) as usize] as char);
        out.push(if c.len() > 1 {
            A[(n >> 6 & 63) as usize] as char
        } else if pad {
            '='
        } else {
            break;
        });
        out.push(if c.len() > 2 {
            A[(n & 63) as usize] as char
        } else if pad {
            '='
        } else {
            break;
        });
    }
    out
}

fn b64url_decode(s: &str) -> Option<Vec<u8>> {
    let val = |c: u8| -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => (c - b'A') as u32,
            b'a'..=b'z' => (c - b'a' + 26) as u32,
            b'0'..=b'9' => (c - b'0' + 52) as u32,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            _ => return None,
        })
    };
    let mut out = Vec::new();
    let mut n = 0u32;
    let mut bits = 0;
    for &c in s.as_bytes() {
        if c == b'=' {
            break;
        }
        n = n << 6 | val(c)? as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((n >> bits) as u8);
        }
    }
    Some(out)
}

/// `2026-12-05T18:00:00.000000Z`
pub fn iso_micros(ms: i64) -> String {
    let days = ms.div_euclid(86_400_000);
    let rem = ms.rem_euclid(86_400_000);
    let (h, m, s, us) = (
        rem / 3_600_000,
        rem % 3_600_000 / 60_000,
        rem % 60_000 / 1000,
        rem % 1000 * 1000,
    );
    // civil_from_days (Howard Hinnant)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m_ = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m_ <= 2 { y + 1 } else { y };
    format!("{y:04}-{m_:02}-{d:02}T{h:02}:{m:02}:{s:02}.{us:06}Z")
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// The session under the one key the Grok CLI expects; other keys in the file stay.
pub fn read_entry() -> Option<Value> {
    let v = std::fs::read_to_string(auth_file())
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())?;
    v.get(&key()).filter(|e| e.is_object()).cloned()
}

pub fn key() -> String {
    format!("{ISSUER}::{CLIENT_ID}")
}

fn write_entry(entry: &Value) -> Result<(), String> {
    let path = auth_file();
    let dir = path.parent().unwrap();
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let mut v = std::fs::read_to_string(&path)
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .unwrap_or_else(|| json!({}));
    if !v.is_object() {
        v = json!({});
    }
    v[key()] = entry.clone();
    let tmp = path.with_extension("json.tango-tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(&v).unwrap() + "\n")
        .map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&tmp, &path).map_err(|e| e.to_string())
}

/// `expires_at` of an entry, in epoch ms.
fn expires_ms(e: &Value) -> Option<i64> {
    let s = e["expires_at"].as_str()?;
    let b = s.as_bytes();
    if b.len() < 19 {
        return None;
    }
    let n = |a: usize, z: usize| s.get(a..z).and_then(|x| x.parse::<i64>().ok());
    let days = crate::liveness::days_from_civil_pub(n(0, 4)?, n(5, 7)?, n(8, 10)?);
    Some(days * 86_400_000 + n(11, 13)? * 3_600_000 + n(14, 16)? * 60_000 + n(17, 19)? * 1000)
}

fn jwt_payload(token: &str) -> Value {
    token
        .split('.')
        .nth(1)
        .and_then(b64url_decode)
        .and_then(|b| String::from_utf8(b).ok())
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| json!({}))
}

fn form(pairs: &[(&str, &str)]) -> String {
    pairs
        .iter()
        .map(|(k, v)| format!("{}={}", k, url_encode(v)))
        .collect::<Vec<_>>()
        .join("&")
}

/// application/x-www-form-urlencoded
pub fn url_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn token_post(body: &str) -> Result<Value, String> {
    let agent = crate::net::agent_for(&format!("{ISSUER}/oauth2/token"), T, T).build();
    let res = agent
        .post(&format!("{ISSUER}/oauth2/token"))
        .set("content-type", "application/x-www-form-urlencoded")
        .send_string(body)
        .map_err(|e| format!("auth.x.ai: {e}"))?;
    let status = res.status();
    let text = res.into_string().map_err(|e| e.to_string())?;
    let v: Value = serde_json::from_str(&text).unwrap_or_else(|_| json!({}));
    if !(200..300).contains(&status) {
        return Err(format!(
            "auth.x.ai: HTTP {status} {}",
            v["error_description"]
                .as_str()
                .or(v["error"].as_str())
                .or(v["message"].as_str())
                .map(String::from)
                .unwrap_or_else(|| text.chars().take(200).collect())
        ));
    }
    Ok(v)
}

/// What `login status` shows: email and expiry, or why there is nothing.
pub fn status() -> Result<Value, String> {
    match read_entry() {
        Some(e) => {
            let exp = expires_ms(&e).unwrap_or(0);
            let fresh = e["refresh_token"]
                .as_str()
                .map(|r| !r.is_empty())
                .unwrap_or(false);
            Ok(json!({
                "loggedIn": true, "email": e["email"], "firstName": e["first_name"],
                "expiresAt": e["expires_at"], "expired": exp <= now_ms(), "refreshable": fresh,
            }))
        }
        None => Ok(json!({"loggedIn": false})),
    }
}

/// The browser flow: bind a loopback port, open the authorize URL, wait for `/callback`.
/// `log` hears progress lines (they go to the user, never the tokens).
pub fn login(log: &dyn Fn(String)) -> Result<Value, String> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")
        .map_err(|e| format!("grok login: no loopback port: {e}"))?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let redirect = format!("http://127.0.0.1:{port}/callback");
    let verifier = format!(
        "{}{}",
        crate::session::uuid_v4().replace('-', ""),
        &crate::session::uuid_v4().replace('-', "")[..28]
    );
    let challenge = b64url(&Sha256::digest(verifier.as_bytes()), false);
    let state = crate::session::uuid_v4();
    let url = format!(
        "{ISSUER}/oauth2/authorize?{}",
        form(&[
            ("response_type", "code"),
            ("client_id", CLIENT_ID),
            ("redirect_uri", redirect.as_str()),
            ("scope", SCOPE),
            ("code_challenge", challenge.as_str()),
            ("code_challenge_method", "S256"),
            ("state", state.as_str()),
        ])
    );
    log(format!(
        "grok login: opening the browser — if it does not open, visit\n{url}"
    ));
    open_browser(&url);
    log(format!("waiting for the login in the browser (5 min) …"));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(300);
    let (code, got_state);
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            return Err("grok login: timed out waiting for the browser".into());
        }
        listener.set_nonblocking(true).map_err(|e| e.to_string())?;
        match listener.accept() {
            Ok((s, _)) => {
                let _ = listener.set_nonblocking(false);
                let mut s = s;
                let _ = s.set_read_timeout(Some(std::time::Duration::from_secs(10)));
                use std::io::{BufRead, Read, Write};
                let mut reader = std::io::BufReader::new(s.try_clone().map_err(|e| e.to_string())?);
                let mut first = String::new();
                let _ = reader.read_line(&mut first);
                let _ = reader.read_to_string(&mut String::new()); // drain headers
                let q = first
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("")
                    .split_once('?')
                    .map(|x| x.1.to_string())
                    .unwrap_or_default();
                let param = |k: &str| {
                    q.split('&')
                        .find_map(|p| p.strip_prefix(&format!("{k}=")))
                        .map(|v| url_decode(v))
                };
                if param("error").is_some() {
                    let _ = write!(s, "HTTP/1.1 200 OK\r\ncontent-type: text/plain; charset=utf-8\r\nconnection: close\r\n\r\nLogin was refused — back to tango.");
                    return Err(format!(
                        "grok login: refused by the browser ({})",
                        param("error").unwrap_or_default()
                    ));
                }
                code = param("code").unwrap_or_default();
                got_state = param("state").unwrap_or_default();
                let _ = write!(s, "HTTP/1.1 200 OK\r\ncontent-type: text/plain; charset=utf-8\r\nconnection: close\r\n\r\nLogged in to Grok — back to tango.");
                break;
            }
            Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(std::time::Duration::from_millis(50))
            }
            Err(e) => return Err(e.to_string()),
        }
    }
    if got_state != state {
        return Err("grok login: state mismatch in the callback".into());
    }
    if code.is_empty() {
        return Err("grok login: no code in the callback".into());
    }
    let tok = token_post(&form(&[
        ("grant_type", "authorization_code"),
        ("code", code.as_str()),
        ("redirect_uri", redirect.as_str()),
        ("client_id", CLIENT_ID),
        ("code_verifier", verifier.as_str()),
    ]))?;
    build_entry(&tok, None)
}

fn url_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' if i + 2 < b.len() => {
                let h = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
                if let (Some(hi), Some(lo)) = (h(b[i + 1]), h(b[i + 2])) {
                    out.push(hi << 4 | lo);
                    i += 3;
                } else {
                    out.push(b[i]);
                    i += 1;
                }
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn open_browser(url: &str) {
    let (prog, arg): (&str, Vec<String>) = if cfg!(target_os = "macos") {
        ("open", vec![url.to_string()])
    } else if cfg!(windows) {
        (
            "cmd",
            vec!["/c".into(), "start".into(), "".into(), url.to_string()],
        )
    } else {
        ("xdg-open", vec![url.to_string()])
    };
    let _ = std::process::Command::new(prog)
        .args(&arg)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

/// From a token response: the access token's claims plus `userinfo`, in the CLI's shape.
fn build_entry(tok: &Value, prev: Option<&Value>) -> Result<Value, String> {
    let access = tok["access_token"]
        .as_str()
        .ok_or("grok login: the token response has no access_token")?;
    let refresh = tok["refresh_token"]
        .as_str()
        .or_else(|| prev.and_then(|p| p["refresh_token"].as_str()))
        .unwrap_or("");
    let claims = jwt_payload(access);
    let agent = crate::net::agent_for(&format!("{ISSUER}/oauth2/userinfo"), T, T).build();
    let info = agent
        .get(&format!("{ISSUER}/oauth2/userinfo"))
        .set("Authorization", &format!("Bearer {access}"))
        .call()
        .ok()
        .and_then(|r| r.into_json::<Value>().ok())
        .unwrap_or_else(|| json!({}));
    let exp_s = claims["exp"]
        .as_i64()
        .map(|e| iso_micros(e * 1000))
        .unwrap_or_else(|| iso_micros(now_ms() + 3600_000));
    let mut e = json!({
        "key": access, "refresh_token": refresh, "auth_mode": "oidc",
        "create_time": iso_micros(now_ms()), "expires_at": exp_s,
        "user_id": claims["sub"], "email": info["email"], "first_name": info["given_name"],
        "principal_type": "User", "principal_id": claims["principal_id"], "team_id": claims["team_id"],
        "oidc_issuer": ISSUER, "oidc_client_id": CLIENT_ID,
    });
    // a refresh keeps what the first login learned
    if let Some(p) = prev {
        for k in ["email", "first_name", "create_time"] {
            if e[k].is_null() {
                e[k] = p[k].clone();
            }
        }
    }
    Ok(e)
}

/// With `~/.grok/auth.json.lock` held for the closure (the CLI refreshes under the same
/// lock: two refreshers at once void the session — a refresh token is single-use).
fn with_lock<T>(f: impl FnOnce() -> T) -> T {
    #[cfg(unix)]
    {
        let _ = std::fs::create_dir_all(lock_file().parent().unwrap());
        if let Ok(file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(lock_file())
        {
            use std::os::unix::io::AsRawFd;
            let _ = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
            let out = f();
            let _ = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) };
            return out;
        }
    }
    f()
}

/// A valid access token for `api.x.ai`, refreshing under the shared lock when it is
/// within five minutes of expiry. The reason names the fix when there is no session.
pub fn access_token() -> Result<String, String> {
    with_lock(|| {
        let e = read_entry().ok_or("not logged in to Grok (tango login grok)")?;
        let exp = expires_ms(&e).unwrap_or(0);
        if exp > now_ms() + 5 * 60_000 {
            return e["key"]
                .as_str()
                .map(String::from)
                .ok_or_else(|| "grok session has no key".to_string());
        }
        let refresh = e["refresh_token"]
            .as_str()
            .filter(|r| !r.is_empty())
            .ok_or("grok session expired and has no refresh token (tango login grok)")?;
        let tok = token_post(&form(&[
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh),
            ("client_id", CLIENT_ID),
        ]))?;
        let e = build_entry(&tok, Some(&e))?;
        let key = e["key"].as_str().unwrap_or("").to_string();
        write_entry(&e)?;
        Ok(key)
    })
}

/// Forget the session (the CLI's own keys in the file stay).
pub fn logout() -> Result<(), String> {
    with_lock(|| {
        let path = auth_file();
        let mut v = std::fs::read_to_string(&path)
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            .unwrap_or_else(|| json!({}));
        let had = v.as_object_mut().map(|o| o.shift_remove(&key())).is_some();
        if had {
            std::fs::write(&path, serde_json::to_string_pretty(&v).unwrap() + "\n")
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn base64url_both_ways() {
        assert_eq!(b64url(b"hello world", false), "aGVsbG8gd29ybGQ");
        assert_eq!(b64url(b"a", false), "YQ");
        assert_eq!(b64url(b"ab", false), "YWI");
        assert_eq!(b64url_decode("aGVsbG8gd29ybGQ").unwrap(), b"hello world");
        assert_eq!(b64url_decode("YQ==").unwrap(), b"a");
    }
    #[test]
    fn time_round_trips() {
        assert_eq!(iso_micros(0), "1970-01-01T00:00:00.000000Z");
        assert_eq!(
            expires_ms(&json!({"expires_at": "2026-12-05T18:00:00.000000Z"})),
            Some(1_796_493_600_000)
        );
        assert_eq!(iso_micros(1_796_493_600_000), "2026-12-05T18:00:00.000000Z");
        let s = iso_micros(1_764_960_000_000);
        assert!(s.ends_with('Z') && s.len() == 27, "{s}");
    }
    #[test]
    fn the_session_list_matches_model_or_id_tail() {
        let ids: Vec<String> = ["grok-4.7", "grok-4.20", "grok-code-fast"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert!(session_offers(
            &json!({"id": "xai/grok-4.7", "model": "grok-4.7"}),
            &ids
        ));
        assert!(
            session_offers(
                &json!({"id": "xai/grok-4.20", "model": "grok-4.20-0309"}),
                &ids
            ),
            "the id's tail counts"
        );
        assert!(!session_offers(
            &json!({"id": "xai/grok-build-0.1", "model": "grok-build-0.1"}),
            &ids
        ));
    }
    fn api_answer() -> Vec<Value> {
        serde_json::from_value(json!([
            {"id": "grok-4.7", "aliases": ["grok-4.7-latest"], "context_length": 500000, "prompt_text_token_price": 20000, "completion_text_token_price": 60000,
             "cached_prompt_text_token_price": 5000, "long_context_threshold": 200000, "prompt_text_token_price_long_context": 40000,
             "completion_text_token_price_long_context": 120000, "cached_prompt_text_token_price_long_context": 10000, "owned_by": "xai"},
            {"id": "grok-4.20-0309-non-reasoning", "aliases": [], "context_length": 1000000, "prompt_text_token_price": 12500, "completion_text_token_price": 25000},
            {"id": "grok-imagine-video", "aliases": ["grok-imagine-video-1.5"], "context_length": 0},
            {"id": "", "context_length": 1}
        ])).unwrap()
    }

    /// The API's 1e-7-USD-per-token prices become tango's USD per million, tier included.
    #[test]
    fn api_prices_become_cost_per_million() {
        let kept = models_from_api(&api_answer());
        assert_eq!(kept.iter().map(|m| m["id"].as_str().unwrap_or("")).collect::<Vec<_>>(), ["grok-4.7", "grok-4.20-0309-non-reasoning", "grok-imagine-video"], "no id, no model");
        assert_eq!(kept[0]["context_length"], 500000);
        assert_eq!(kept[0]["cost"], json!({"input": 2.0, "output": 6.0, "cacheRead": 0.5, "tiers": [{"above": 200000, "input": 4.0, "output": 12.0, "cacheRead": 1.0}]}), "grok-4.7's list prices, as the old hand-written preset had them");
        assert_eq!(kept[1]["cost"], json!({"input": 1.25, "output": 2.5, "cacheRead": 0.0}), "no long-context prices, no tier");
        assert!(kept[2].get("cost").is_none(), "an image/video model carries no token prices");
    }

    /// A session list over an hour old is still answered at once; the refetch runs behind.
    #[test]
    fn a_stale_session_list_is_used_at_once_and_refetched_behind() {
        let _g = crate::ENV_MUTEX.lock().unwrap();
        let dir = std::env::temp_dir().join(format!("tango-grok-bg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(".grok")).unwrap();
        std::fs::create_dir_all(dir.join("cache")).unwrap();
        let names = ["HOME", "TANGO_HOME", "HTTPS_PROXY", "https_proxy", "NO_PROXY", "no_proxy"];
        let saved: Vec<_> = names.iter().map(|k| (*k, std::env::var_os(k))).collect();
        // a proxy that takes the connection and never answers: the fetch can only time out
        let hang = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let proxy = format!("http://{}", hang.local_addr().unwrap());
        std::thread::spawn(move || {
            let mut held = Vec::new();
            for s in hang.incoming() {
                held.extend(s.ok());
            }
        });
        std::env::set_var("HOME", &dir);
        std::env::set_var("TANGO_HOME", &dir);
        for k in ["HTTPS_PROXY", "https_proxy"] {
            std::env::set_var(k, &proxy);
        }
        for k in ["NO_PROXY", "no_proxy"] {
            std::env::remove_var(k);
        }
        let entry = json!({key(): {"key": "k", "expires_at": "2999-01-01T00:00:00Z"}});
        std::fs::write(auth_file(), entry.to_string()).unwrap();
        let stale = json!({"at": 0, "ids": ["grok-4.7"], "models": [{"id": "grok-4.7", "cost": {"input": 2.0, "output": 6.0}}]});
        std::fs::write(models_cache(), stale.to_string()).unwrap();
        let t = std::time::Instant::now();
        let c = session_cache_at(now_ms(), std::time::Duration::from_secs(5)).unwrap();
        assert!(t.elapsed() < std::time::Duration::from_millis(500), "waited {:?}", t.elapsed());
        assert_eq!(c["ids"], json!(["grok-4.7"]), "the stale copy, at once");
        assert!(REFRESHING.load(std::sync::atomic::Ordering::SeqCst), "a refetch runs behind");
        for (k, v) in saved {
            match v {
                Some(v) => std::env::set_var(k, v),
                None => std::env::remove_var(k),
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A login is enough: every chat model the session lists becomes an `xai/<model>` spec.
    #[test]
    fn the_session_list_becomes_model_specs() {
        let specs = specs_from_list(&models_from_api(&api_answer()));
        assert_eq!(specs.iter().map(|s| s["id"].as_str().unwrap_or("")).collect::<Vec<_>>(), ["xai/grok-4.7", "xai/grok-4.20-0309-non-reasoning"], "video models stay out; no alias rows");
        let g = &specs[0];
        assert_eq!((g["provider"].as_str(), g["model"].as_str(), g["platform"].as_str(), g["apiKey"].as_str()), (Some("xai"), Some("grok-4.7"), Some("Grok login"), Some("XAI_API_KEY")));
        assert_eq!((g["contextWindow"].as_u64(), g["baseUrl"].as_str()), (Some(500000), Some("https://api.x.ai/v1")));
        assert_eq!(g["efforts"], json!(["low", "medium", "high", "xhigh"]));
        assert_eq!(g["cost"]["input"], 2.0);
        let nr = &specs[1];
        assert_eq!((nr["reasoning"].as_bool(), nr["efforts"].as_array().map(|a| a.len())), (Some(false), Some(0)), "a non-reasoning model takes no effort");
    }

    #[test]
    fn the_flagship_is_the_dearest_reasoning_model() {
        let s = |id: &str, input: f64, reasoning: bool| {
            json!({"id": format!("xai/{id}"), "model": id, "reasoning": reasoning, "cost": {"input": input}})
        };
        let specs = vec![
            s("grok-4.7", 2.0, true),
            s("grok-4.7-fast", 0.2, true),
            s("grok-4.20", 2.0, true),
            s("grok-4.7-non-reasoning", 2.0, false),
        ];
        let m = default_from_specs(&specs).unwrap();
        assert_eq!(m["id"], "xai/grok-4.20", "dearest prompt price wins; a tie keeps the API's last");
        assert!(default_from_specs(&[]).is_none());
    }

    fn claims_and_form() {
        let p = jwt_payload("x.eyJzdWIiOiJ1MSIsImV4cCI6MTc2NDk2MDAwMH0.sig");
        assert_eq!(p["sub"], "u1");
        assert_eq!(form(&[("a", "b c&d")]), "a=b%20c%26d");
    }
}

/// The models a logged-in session may use (`GET api.x.ai/v1/models`, ids and aliases), cached
/// on disk under the tango home for an hour; a failed fetch falls back to the stale copy.
/// None: no session, or nothing known yet — callers then do not filter.
pub fn session_models() -> Option<Vec<String>> {
    session_models_at(now_ms())
}

fn session_models_at(now: i64) -> Option<Vec<String>> {
    let c = session_cache_at(now, T)?;
    c["ids"].as_array().map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
}

/// The session's model list as model specs: one `xai/<model>` per model `api.x.ai/v1/models`
/// names, whether or not a preset or models.json names it — a login is all it takes. Image and
/// video models stay out (by name, like the gateways' catalogs); aliases are not listed.
pub fn session_specs() -> Vec<Value> {
    let Some(c) = session_cache_at(now_ms(), std::time::Duration::from_secs(5)) else { return Vec::new() };
    specs_from_list(c["models"].as_array().map(|a| a.as_slice()).unwrap_or(&[]))
}

fn models_cache() -> std::path::PathBuf {
    crate::paths::tango_dir().join("cache").join("grok-models.json")
}

/// `GET api.x.ai/v1/models` → what tango keeps per model: id, context window and the list
/// prices. The API's prices are in 1e-7 USD per token (grok-4.7: prompt 20000 = $2 per million);
/// tango's are USD per million tokens, with a tier for prompts past `long_context_threshold`.
fn models_from_api(data: &[Value]) -> Vec<Value> {
    let price = |m: &Value, k: &str| m[k].as_f64().map(|p| p / 10_000.0).filter(|p| *p > 0.0);
    data.iter()
        .filter_map(|m| {
            let id = m["id"].as_str().filter(|s| !s.is_empty())?.to_string();
            let mut out = json!({"id": id, "context_length": m["context_length"].as_u64().unwrap_or(0)});
            if let (Some(input), Some(output)) = (price(m, "prompt_text_token_price"), price(m, "completion_text_token_price")) {
                let mut cost = json!({"input": input, "output": output, "cacheRead": price(m, "cached_prompt_text_token_price").unwrap_or(0.0)});
                if let (Some(above), Some(li), Some(lo)) = (m["long_context_threshold"].as_u64(), price(m, "prompt_text_token_price_long_context"), price(m, "completion_text_token_price_long_context")) {
                    cost["tiers"] = json!([{"above": above, "input": li, "output": lo, "cacheRead": price(m, "cached_prompt_text_token_price_long_context").unwrap_or(0.0)}]);
                }
                out["cost"] = cost;
            }
            Some(out)
        })
        .collect()
}

/// The cached list. Under an hour old it is used as is; older, it is still used at once while
/// one background thread fetches a new copy (nothing waits on the network). Only with no
/// usable copy at all — a first login, or a cache from before the list was kept per model —
/// does the caller wait for the fetch.
fn session_cache_at(now: i64, timeout: std::time::Duration) -> Option<Value> {
    read_entry()?;
    let cached: Option<Value> = std::fs::read_to_string(models_cache()).ok().and_then(|t| serde_json::from_str(&t).ok());
    match cached {
        Some(c) if c["ids"].is_array() && c["models"].is_array() => {
            if now - c["at"].as_i64().unwrap_or(0) >= 3_600_000 {
                refresh_in_background(now, timeout);
            }
            Some(c)
        }
        stale => fetch_session_models(now, timeout).or(stale),
    }
}

static REFRESHING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// One refresh at a time: a burst of callers on a stale cache starts a single fetch.
fn refresh_in_background(now: i64, timeout: std::time::Duration) {
    use std::sync::atomic::Ordering;
    if REFRESHING.swap(true, Ordering::SeqCst) {
        return;
    }
    std::thread::spawn(move || {
        let _ = fetch_session_models(now, timeout);
        REFRESHING.store(false, Ordering::SeqCst);
    });
}

/// `GET api.x.ai/v1/models` now; the result is written to the cache. None when it fails.
fn fetch_session_models(now: i64, timeout: std::time::Duration) -> Option<Value> {
    let path = models_cache();
    let fetched = access_token().ok().and_then(|key| {
        let agent = crate::net::agent_for("https://api.x.ai/v1/models", timeout, timeout).build();
        let res = agent.get("https://api.x.ai/v1/models").set("Authorization", &format!("Bearer {key}")).call().ok()?;
        let v = res.into_json::<Value>().ok()?;
        let data: Vec<Value> = v["data"].as_array().cloned()?;
        let models = models_from_api(&data);
        let mut ids: Vec<String> = Vec::new();
        for m in &data {
            ids.extend(m["id"].as_str().map(String::from));
            if let Some(a) = m["aliases"].as_array() {
                ids.extend(a.iter().filter_map(|x| x.as_str().map(String::from)));
            }
        }
        Some(json!({"at": now, "ids": ids, "models": models}))
    });
    let fresh = fetched?;
    let _ = std::fs::create_dir_all(path.parent().unwrap());
    let _ = std::fs::write(&path, fresh.to_string());
    Some(fresh)
}

/// The chat models of a kept list as specs. `apiKey` names `XAI_API_KEY`: with none set,
/// resolve_api_key uses the login session for provider `xai`. No preset knowledge is needed.
fn specs_from_list(models: &[Value]) -> Vec<Value> {
    models
        .iter()
        .filter(|m| m["cost"].is_object())
        .filter_map(|m| {
            let id = m["id"].as_str()?;
            if crate::gateways::gateway_model_hidden(id, &json!({})) {
                return None;
            }
            let reasoning = !id.contains("non-reasoning");
            Some(json!({
                "id": format!("xai/{id}"),
                "region": "intl",
                "provider": "xai",
                "platform": "Grok login",
                "model": id,
                "api": "openai-completions",
                "baseUrl": "https://api.x.ai/v1",
                "apiKey": "XAI_API_KEY",
                "contextWindow": m["context_length"].as_u64().filter(|c| *c > 0).unwrap_or(131_072),
                "maxTokens": 32768,
                "reasoning": reasoning,
                "vision": true,
                "efforts": if reasoning { json!(["low", "medium", "high", "xhigh"]) } else { json!([]) },
                "cost": m["cost"].clone(),
            }))
        })
        .collect()
}

/// The model a fresh login switches to when the session is on no `xai/…` model: the flagship of
/// the session's list — the chat model with the dearest prompt price (ties keep the API's order).
/// None: the list is not known yet (the picker still shows it once it is).
pub fn session_default_model() -> Option<Value> {
    default_from_specs(&session_specs())
}

fn default_from_specs(specs: &[Value]) -> Option<Value> {
    specs
        .iter()
        .filter(|s| s["reasoning"] == json!(true))
        .max_by(|a, b| {
            let price = |s: &Value| s["cost"]["input"].as_f64().unwrap_or(0.0);
            price(a).partial_cmp(&price(b)).unwrap_or(std::cmp::Ordering::Equal)
        })
        .cloned()
}

/// Whether the session's model list (when known) offers this spec: `model` or the id's tail.
pub fn session_offers(spec: &Value, ids: &[String]) -> bool {
    let model = spec["model"].as_str().unwrap_or("");
    let tail = spec["id"]
        .as_str()
        .and_then(|id| id.rsplit('/').next())
        .unwrap_or("");
    ids.iter()
        .any(|i| !i.is_empty() && (i == model || i == tail))
}
