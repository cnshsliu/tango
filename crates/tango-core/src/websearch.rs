//! Web-search pure parts ported from src/core/tools/web-search.ts: entity decoding, Bing
//! markup parsing / ck/a unwrap, backend pick and result formatting. Network backends land
//! with the M5 HTTP client; these are the byte-exact pieces parity can pin today.
use serde_json::Value;

fn named(n: &str) -> Option<&'static str> {
    Some(match n {
        "nbsp" | "ensp" | "emsp" | "thinsp" => " ",
        "lt" => "<",
        "gt" => ">",
        "quot" => "\"",
        "apos" => "'",
        "mdash" => "—",
        "ndash" => "–",
        "hellip" => "…",
        "middot" => "·",
        "bull" => "•",
        "copy" => "©",
        "reg" => "®",
        "trade" => "™",
        "laquo" => "«",
        "raquo" => "»",
        "ldquo" => "“",
        "rdquo" => "”",
        "lsquo" => "‘",
        "rsquo" => "’",
        "times" => "×",
        "yen" => "¥",
        _ => return None,
    })
}

pub fn decode_entities(s: &str) -> String {
    let re = regex::Regex::new(r"(?i)&([a-z]+);").unwrap();
    let s = re.replace_all(s, |c: &regex::Captures| {
        named(&c[1].to_lowercase())
            .map(|x| x.to_string())
            .unwrap_or_else(|| c[0].to_string())
    });
    let re = regex::Regex::new(r"(?i)&#x([0-9a-f]+);").unwrap();
    let s = re.replace_all(&s, |c: &regex::Captures| {
        u32::from_str_radix(&c[1], 16)
            .ok()
            .and_then(char::from_u32)
            .map(|ch| ch.to_string())
            .unwrap_or_else(|| c[0].to_string())
    });
    let re = regex::Regex::new(r"&#(\d+);").unwrap();
    let s = re.replace_all(&s, |c: &regex::Captures| {
        c[1].parse::<u32>()
            .ok()
            .and_then(char::from_u32)
            .map(|ch| ch.to_string())
            .unwrap_or_else(|| c[0].to_string())
    });
    s.replace("&amp;", "&")
}

pub fn strip_tags(s: &str) -> String {
    let re = regex::Regex::new(r"<[^>]+>").unwrap();
    let t = re.replace_all(s, "");
    let ws = regex::Regex::new(r"\s+").unwrap();
    ws.replace_all(&decode_entities(&t), " ").trim().to_string()
}

/// Bing wraps results in /ck/a?...&u=a1<base64url(target)>; unwrap to the real URL.
pub fn unwrap_bing(href: &str) -> String {
    let raw = decode_entities(href);
    if let Ok(u) = url::Url::parse(&raw) {
        if u.host_str()
            .map(|h| h.ends_with("bing.com"))
            .unwrap_or(false)
        {
            if let Some(enc) = u
                .query_pairs()
                .find(|(k, _)| k == "u")
                .map(|(_, v)| v.into_owned())
            {
                if let Some(b64) = enc.strip_prefix("a1") {
                    if let Ok(bytes) = base64_url_decode(b64) {
                        if let Ok(s) = String::from_utf8(bytes) {
                            return s;
                        }
                    }
                }
            }
        }
    }
    raw
}

fn base64_url_decode(s: &str) -> Result<Vec<u8>, ()> {
    const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = Vec::new();
    let mut buf: u32 = 0;
    let mut bits = 0u32;
    for ch in s.bytes() {
        if ch == b'=' {
            continue;
        }
        let v = match T.iter().position(|&t| t == ch) {
            Some(p) => p as u32,
            None => continue,
        };
        buf = (buf << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xff) as u8);
        }
    }
    Ok(out)
}

#[derive(Clone, Debug, PartialEq)]
pub struct SearchResult {
    pub title: String,
    pub url: String,
    pub snippet: String,
}

pub fn parse_bing(html: &str) -> Vec<SearchResult> {
    let mut out = Vec::new();
    let a_re =
        regex::Regex::new(r#"<h2[^>]*>\s*<a[^>]*href="([^"]+)"[^>]*>([\s\S]*?)</a>"#).unwrap();
    let p_re = regex::Regex::new(r"<p[^>]*>([\s\S]*?)</p>").unwrap();
    for item in html.split("<li class=\"b_algo\"").skip(1) {
        let a = match a_re.captures(item) {
            Some(c) => c,
            None => continue,
        };
        let p = p_re
            .captures(item)
            .map(|c| c[1].to_string())
            .unwrap_or_default();
        out.push(SearchResult {
            url: unwrap_bing(&a[1]),
            title: strip_tags(&a[2]),
            snippet: strip_tags(&p),
        });
    }
    out
}

pub const BACKENDS: &[(&str, Option<&str>)] = &[
    ("tavily", Some("TAVILY_API_KEY")),
    ("bocha", Some("BOCHA_API_KEY")),
    ("brave", Some("BRAVE_API_KEY")),
    ("bing", None),
];

/// TANGO_SEARCH picks a backend by name; otherwise the first whose key is set, else bing.
pub fn pick_backend(env: &dyn Fn(&str) -> Option<String>) -> Result<String, String> {
    if let Some(wanted) = env("TANGO_SEARCH") {
        if !wanted.is_empty() {
            return BACKENDS
                .iter()
                .find(|(n, _)| *n == wanted)
                .map(|(n, _)| n.to_string())
                .ok_or_else(|| {
                    format!(
                        "TANGO_SEARCH={wanted}: unknown backend ({})",
                        BACKENDS
                            .iter()
                            .map(|(n, _)| *n)
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                });
        }
    }
    Ok(BACKENDS
        .iter()
        .find(|(_, e)| {
            e.map(|k| env(k).map(|v| !v.is_empty()).unwrap_or(false))
                .unwrap_or(true)
        })
        .map(|(n, _)| n.to_string())
        .unwrap_or_else(|| "bing".to_string()))
}

pub fn format_results(results: &[SearchResult]) -> String {
    results
        .iter()
        .enumerate()
        .map(|(i, r)| format!("[{}] {}\n{}\n{}", i + 1, r.title, r.url, r.snippet))
        .collect::<Vec<_>>()
        .join("\n\n")
}

pub fn results_to_json(rs: &[SearchResult]) -> Value {
    Value::Array(
        rs.iter()
            .map(|r| serde_json::json!({"url": r.url, "title": r.title, "snippet": r.snippet}))
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn entities() {
        assert_eq!(
            decode_entities("&lt;&amp;&#x4F60;&#22909;&nope;"),
            "<&你好&nope;"
        );
    }
    #[test]
    fn bing_unwrap() {
        let href = format!(
            "https://www.bing.com/ck/a?u=a1{}",
            base64_url_encode(b"https://example.com/")
        );
        assert_eq!(unwrap_bing(&href), "https://example.com/");
        assert_eq!(unwrap_bing("https://x.y/"), "https://x.y/");
    }
    fn base64_url_encode(b: &[u8]) -> String {
        const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let mut out = String::new();
        for chunk in b.chunks(3) {
            let n = ((chunk[0] as u32) << 16)
                | ((*chunk.get(1).unwrap_or(&0) as u32) << 8)
                | *chunk.get(2).unwrap_or(&0) as u32;
            out.push(T[(n >> 18) as usize & 63] as char);
            out.push(T[(n >> 12) as usize & 63] as char);
            if chunk.len() > 1 {
                out.push(T[(n >> 6) as usize & 63] as char);
            }
            if chunk.len() > 2 {
                out.push(T[n as usize & 63] as char);
            }
        }
        out
    }
    #[test]
    fn pick() {
        let env = |k: &str| {
            if k == "TANGO_SEARCH" {
                Some("brave".to_string())
            } else {
                None
            }
        };
        assert_eq!(pick_backend(&env).unwrap(), "brave");
        let env = |k: &str| {
            if k == "TANGO_SEARCH" {
                Some("nope".to_string())
            } else {
                None
            }
        };
        assert!(pick_backend(&env).is_err());
        let env = |_: &str| None;
        assert_eq!(pick_backend(&env).unwrap(), "bing");
    }
}

// ---------- web_search execute (src/core/tools/web-search.ts) ----------

const UA: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0 Safari/537.36";

fn agent_for(url: &str) -> ureq::Agent {
    let t = std::time::Duration::from_secs(30);
    crate::net::agent_for(url, t, t).build()
}

fn send_json(req: ureq::Request, body: Value) -> Result<ureq::Response, String> {
    match req.send_json(body) {
        Ok(r) => Ok(r),
        Err(ureq::Error::Status(code, r)) => {
            let body = r.into_string().unwrap_or_default();
            Err(format!(
                "HTTP {code} {}",
                body.chars().take(300).collect::<String>()
            ))
        }
        Err(e) => Err(e.to_string()),
    }
}

fn call_status_only(req: ureq::Request) -> Result<ureq::Response, String> {
    match req.call() {
        Ok(r) => Ok(r),
        Err(ureq::Error::Status(code, _)) => Err(format!("HTTP {code}")),
        Err(e) => Err(e.to_string()),
    }
}

fn map_results(
    v: &Value,
    path: &[&str],
    title: &str,
    url: &str,
    snippet: &[&str],
    strip: bool,
) -> Vec<SearchResult> {
    let mut cur = v;
    for k in path {
        cur = match cur.get(k) {
            Some(x) => x,
            None => return vec![],
        };
    }
    cur.as_array()
        .map(|a| {
            a.iter()
                .map(|r| {
                    let sn = snippet
                        .iter()
                        .find_map(|k| r.get(k).and_then(Value::as_str))
                        .unwrap_or("");
                    SearchResult {
                        title: r
                            .get(title)
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        url: r.get(url).and_then(Value::as_str).unwrap_or("").to_string(),
                        snippet: if strip {
                            strip_tags(sn)
                        } else {
                            sn.to_string()
                        },
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

pub fn search_backend(name: &str, query: &str, count: u64) -> Result<Vec<SearchResult>, String> {
    let key = |k: &str| crate::env_file::env_value(k).unwrap_or_default();
    match name {
        "tavily" => {
            let r = send_json(
                agent_for("https://api.tavily.com/search")
                    .post("https://api.tavily.com/search")
                    .set(
                        "authorization",
                        &format!("Bearer {}", key("TAVILY_API_KEY")),
                    ),
                serde_json::json!({"query": query, "max_results": count}),
            )?;
            let j: Value = r.into_json().map_err(|e| e.to_string())?;
            Ok(map_results(
                &j,
                &["results"],
                "title",
                "url",
                &["content"],
                false,
            ))
        }
        "bocha" => {
            let r = send_json(
                agent_for("https://api.bochaai.com/v1/web-search")
                    .post("https://api.bochaai.com/v1/web-search")
                    .set("authorization", &format!("Bearer {}", key("BOCHA_API_KEY"))),
                serde_json::json!({"query": query, "count": count, "summary": true}),
            )?;
            let j: Value = r.into_json().map_err(|e| e.to_string())?;
            Ok(map_results(
                &j,
                &["data", "webPages", "value"],
                "name",
                "url",
                &["summary", "snippet"],
                false,
            ))
        }
        "brave" => {
            let r = call_status_only(
                agent_for("https://api.search.brave.com/")
                    .get(&format!(
                        "https://api.search.brave.com/res/v1/web/search?q={}&count={count}",
                        urlencode(query)
                    ))
                    .set("accept", "application/json")
                    .set("x-subscription-token", &key("BRAVE_API_KEY")),
            )?;
            let j: Value = r.into_json().map_err(|e| e.to_string())?;
            Ok(map_results(
                &j,
                &["web", "results"],
                "title",
                "url",
                &["description"],
                true,
            ))
        }
        _ => {
            let r = call_status_only(
                agent_for("https://www.bing.com/")
                    .get(&format!(
                        "https://www.bing.com/search?q={}&count={count}",
                        urlencode(query)
                    ))
                    .set("user-agent", UA)
                    .set("accept-language", "zh-CN,zh;q=0.9,en;q=0.8"),
            )?;
            let html = r.into_string().map_err(|e| e.to_string())?;
            Ok(parse_bing(&html))
        }
    }
}

fn urlencode(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

pub fn search_tool(query: &str, count: Option<u64>) -> Value {
    let count = count.unwrap_or(8);
    let backend = match pick_backend(&|k| crate::env_file::env_value(k)) {
        Ok(b) => b,
        Err(e) => return crate::tools::error(e),
    };
    let clamped = count.clamp(1, 20);
    match search_backend(&backend, query, clamped) {
        Err(e) => crate::tools::error(format!("web_search failed ({backend}): {e}")),
        Ok(rs) => {
            let rs: Vec<SearchResult> = rs.into_iter().take(count as usize).collect();
            if rs.is_empty() {
                return crate::tools::text(format!("no results ({backend})"));
            }
            crate::tools::text(crate::tools::truncate(
                &format!("{}\n\n(via {backend})", format_results(&rs)),
                crate::tools::MAX_OUTPUT,
            ))
        }
    }
}

#[cfg(test)]
mod exec_tests {
    use super::*;
    #[test]
    fn maps() {
        let j = serde_json::json!({"results":[{"title":"t","url":"u","content":"c"}]});
        let rs = map_results(&j, &["results"], "title", "url", &["content"], false);
        assert_eq!(rs.len(), 1);
        assert_eq!(rs[0].snippet, "c");
        let j = serde_json::json!({"web":{"results":[{"title":"t","url":"u","description":"<b>x</b>  y"}]}});
        assert_eq!(
            map_results(
                &j,
                &["web", "results"],
                "title",
                "url",
                &["description"],
                true
            )[0]
            .snippet,
            "x y"
        );
        assert!(map_results(
            &serde_json::json!({}),
            &["results"],
            "title",
            "url",
            &["content"],
            false
        )
        .is_empty());
    }
    #[test]
    fn unknown_backend_error() {
        std::env::set_var("TANGO_SEARCH", "nope");
        let v = search_tool("q", None);
        assert_eq!(v["isError"], serde_json::json!(true));
        assert!(v["content"][0]["text"]
            .as_str()
            .unwrap()
            .starts_with("TANGO_SEARCH=nope: unknown backend"));
        std::env::remove_var("TANGO_SEARCH");
    }
}
