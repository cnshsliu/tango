//! web_fetch pure parts ported from src/core/tools/web-fetch.ts: HTML → markdown-ish text and
//! charset-aware decoding. The TS uses regex backreferences/lookahead the regex crate lacks,
//! so the paired-tag and list rules are hand-scanned with identical semantics.
use crate::websearch::decode_entities;

fn ci_find(hay: &str, needle: &str, from: usize) -> Option<usize> {
    let h = hay.to_lowercase();
    let n = needle.to_lowercase();
    h[from..].find(&n).map(|i| from + i)
}

fn word_boundary(b: &[u8], i: usize) -> bool {
    // \b after the tag name: next char must not be a word char
    match b.get(i) {
        None => true,
        Some(c) => !(c.is_ascii_alphanumeric() || *c == b'_'),
    }
}

/// Remove `<name …>…</name>` spans (non-greedy to the first matching close), case-insensitive.
fn remove_paired(html: &str, names: &[&str]) -> String {
    let mut s = html.to_string();
    loop {
        let low = s.to_lowercase();
        let mut best: Option<(usize, usize)> = None;
        for name in names {
            let open = format!("<{name}");
            let mut from = 0usize;
            while let Some(at) = low[from..].find(&open).map(|i| from + i) {
                let after = at + open.len();
                if word_boundary(s.as_bytes(), after) {
                    let close = format!("</{name}>");
                    if let Some(end) = low[after..].find(&close).map(|i| after + i + close.len()) {
                        if best.map(|(b, _)| at < b).unwrap_or(true) {
                            best = Some((at, end));
                        }
                        break;
                    }
                }
                from = after;
            }
        }
        match best {
            Some((a, b)) => s = format!("{}{}", &s[..a], &s[b..]),
            None => break,
        }
    }
    s
}

fn comments_removed(html: &str) -> String {
    let mut s = html.to_string();
    while let Some(a) = s.find("<!--") {
        match s[a + 4..].find("-->") {
            Some(e) => s = format!("{}{}", &s[..a], &s[a + 4 + e + 3..]),
            None => {
                s = s[..a].to_string();
                break;
            }
        }
    }
    s
}

fn abs_url(href: &str, base: Option<&str>) -> String {
    let decoded = decode_entities(href);
    if let Some(b) = base {
        if let Ok(base_u) = url::Url::parse(b) {
            if let Ok(u) = base_u.join(&decoded) {
                return u.to_string();
            }
        }
    }
    href.to_string()
}

fn strip_tags(s: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for c in s.chars() {
        if c == '<' {
            in_tag = true;
        } else if c == '>' {
            in_tag = false;
        } else if !in_tag {
            out.push(c);
        }
    }
    out
}

/// Turn an HTML page into markdown-ish text: headings, links, list items and paragraphs survive.
pub fn html_to_text(html: &str, base: Option<&str>) -> (String, String) {
    let title = {
        let low = html.to_lowercase();
        let t = match low.find("<title") {
            Some(a) => {
                let gt = html[a..].find('>').map(|i| a + i + 1).unwrap_or(html.len());
                match low[gt..].find("</title>").map(|i| gt + i) {
                    Some(e) => html[gt..e].to_string(),
                    None => String::new(),
                }
            }
            None => String::new(),
        };
        let ws = regex::Regex::new(r"\s+").unwrap();
        ws.replace_all(&decode_entities(&t), " ").trim().to_string()
    };
    let html = comments_removed(html);
    let html = remove_paired(&html, &["script", "style", "noscript", "svg", "template", "iframe", "textarea"]);
    let mut body = {
        let low = html.to_lowercase();
        match low.find("<body") {
            Some(a) => {
                let gt = html[a..].find('>').map(|i| a + i + 1).unwrap_or(html.len());
                match low.rfind("</body>") {
                    Some(e) if e >= gt => html[gt..e].to_string(),
                    _ => html.clone(),
                }
            }
            None => html.clone(),
        }
    };
    // prefer <main>/<article> when the page marks it and it is big enough
    {
        let low = body.to_lowercase();
        let mut at = 0usize;
        let mut found: Option<String> = None;
        while at < body.len() {
            let lt = match body[at..].find('<') {
                Some(i) => at + i,
                None => break,
            };
            let mut tag: Option<&str> = None;
            for name in ["main", "article"] {
                let open = format!("<{name}");
                if low[lt..].starts_with(&open) && word_boundary(body.as_bytes(), lt + open.len()) {
                    tag = Some(name);
                    break;
                }
            }
            if let Some(name) = tag {
                let close = format!("</{name}>");
                if let Some(e) = low[lt..].find(&close).map(|i| lt + i) {
                    let gt = body[lt..e].find('>').map(|i| lt + i + 1).unwrap_or(e);
                    let inner = body[gt..e].to_string();
                    if inner.len() > 500 {
                        found = Some(inner);
                    }
                    break;
                }
            }
            at = lt + 1;
        }
        if let Some(inner) = found {
            body = inner;
        }
    }
    let body = remove_paired(&body, &["head", "nav", "footer", "form"]);
    // headings
    let body = {
        // regex crate has no backreference: scan manually
        let mut out = String::new();
        let low = body.to_lowercase();
        let mut i = 0usize;
        let mut last = 0usize;
        while i < body.len() {
            let lt = match body[i..].find('<') {
                Some(x) => i + x,
                None => break,
            };
            let name: Option<usize> = (1..=6).find(|n| {
                let open = format!("<h{n}");
                low[lt..].starts_with(&open) && word_boundary(body.as_bytes(), lt + open.len())
            });
            if let Some(n) = name {
                let close = format!("</h{n}>");
                if let Some(e) = low[lt..].find(&close).map(|x| lt + x) {
                    let gt = body[lt..e].find('>').map(|x| lt + x + 1).unwrap_or(e);
                    out.push_str(&body[last..lt]);
                    out.push_str(&format!("\n\n{} {}\n\n", "#".repeat(n), &body[gt..e]));
                    last = e + close.len();
                    i = last;
                    continue;
                }
            }
            i = lt + 1;
        }
        out.push_str(&body[last..]);
        out
    };
    // anchors
    let body = {
        let mut out = String::new();
        let low = body.to_lowercase();
        let mut i = 0usize;
        let mut last = 0usize;
        while i < body.len() {
            let lt = match body[i..].find('<') {
                Some(x) => i + x,
                None => break,
            };
            if low[lt..].starts_with("<a") && word_boundary(body.as_bytes(), lt + 2) {
                let gt = match body[lt..].find('>') {
                    Some(x) => lt + x,
                    None => {
                        i = lt + 1;
                        continue;
                    }
                };
                let attrs = &body[lt + 2..gt];
                let href = regex::Regex::new(r##"href="([^"#][^"]*)""##).unwrap().captures(attrs).map(|c| c[1].to_string());
                let close = match low[gt..].find("</a>") {
                    Some(x) => gt + x,
                    None => {
                        i = lt + 1;
                        continue;
                    }
                };
                if let Some(href) = href {
                    let label = strip_tags(&body[gt + 1..close]).trim().to_string();
                    out.push_str(&body[last..lt]);
                    if !label.is_empty() {
                        out.push_str(&format!("[{}]({})", label, abs_url(&href, base)));
                    }
                    last = close + 4;
                    i = last;
                    continue;
                }
            }
            i = lt + 1;
        }
        out.push_str(&body[last..]);
        out
    };
    let mut s = body;
    s = regex::Regex::new(r"(?i)<li[^>]*>").unwrap().replace_all(&s, "\n- ").into_owned();
    // <pre>…</pre> → fenced block
    s = {
        let low = s.to_lowercase();
        let mut out = String::new();
        let mut i = 0usize;
        let mut last = 0usize;
        while i < s.len() {
            let lt = match s[i..].find('<') {
                Some(x) => i + x,
                None => break,
            };
            if low[lt..].starts_with("<pre") && word_boundary(s.as_bytes(), lt + 4) {
                if let Some(e) = low[lt..].find("</pre>").map(|x| lt + x) {
                    let gt = s[lt..e].find('>').map(|x| lt + x + 1).unwrap_or(e);
                    out.push_str(&s[last..lt]);
                    out.push_str(&format!("\n\n```\n{}\n```\n\n", &s[gt..e]));
                    last = e + 6;
                    i = last;
                    continue;
                }
            }
            i = lt + 1;
        }
        out.push_str(&s[last..]);
        out
    };
    s = regex::Regex::new(r"(?i)<br\s*/?>").unwrap().replace_all(&s, "\n").into_owned();
    s = regex::Regex::new(r"(?i)</(p|div|section|tr|table|ul|ol|blockquote|header)>").unwrap().replace_all(&s, "\n\n").into_owned();
    s = regex::Regex::new(r"(?i)<(td|th)[^>]*>").unwrap().replace_all(&s, " | ").into_owned();
    s = regex::Regex::new(r"<[^>]+>").unwrap().replace_all(&s, "").into_owned();
    let mut s = decode_entities(&s);
    s = regex::Regex::new(r"[ \t\x0c\x0b\r]+").unwrap().replace_all(&s, " ").into_owned();
    s = regex::Regex::new(r" *\n *").unwrap().replace_all(&s, "\n").into_owned();
    // ^- *\n+(?=\S) → "- " (lookahead hand-scanned)
    s = {
        let b = s.as_bytes();
        let mut out = String::new();
        let mut i = 0usize;
        let mut last = 0usize;
        while i < b.len() {
            let line_start = i == 0 || b[i - 1] == b'\n';
            if line_start && b[i] == b'-' {
                let mut j = i + 1;
                while j < b.len() && b[j] == b' ' {
                    j += 1;
                }
                let mut k = j;
                while k < b.len() && b[k] == b'\n' {
                    k += 1;
                }
                if k > j && k < b.len() && !s[k..].chars().next().map(|c| c.is_whitespace()).unwrap_or(true) {
                    out.push_str(&s[last..i]);
                    out.push_str("- ");
                    last = k;
                    i = k;
                    continue;
                }
            }
            i += 1;
        }
        out.push_str(&s[last..]);
        out
    };
    // ^- *$\n? → "" (empty list markers)
    s = {
        let b = s.as_bytes();
        let mut out = String::new();
        let mut i = 0usize;
        let mut last = 0usize;
        while i < b.len() {
            let line_start = i == 0 || b[i - 1] == b'\n';
            if line_start && b[i] == b'-' {
                let mut j = i + 1;
                while j < b.len() && b[j] == b' ' {
                    j += 1;
                }
                if j >= b.len() || b[j] == b'\n' {
                    let end = if j < b.len() { j + 1 } else { j };
                    out.push_str(&s[last..i]);
                    last = end;
                    i = end;
                    continue;
                }
            }
            i += 1;
        }
        out.push_str(&s[last..]);
        out
    };
    s = regex::Regex::new(r"\n{3,}").unwrap().replace_all(&s, "\n\n").into_owned();
    (title, s.trim().to_string())
}

/// Honour the header charset, else a <meta charset> in the first 2KB; GBK pages are common in China.
pub fn decode(bytes: &[u8], content_type: &str) -> String {
    let sniff: String = bytes.iter().take(2048).map(|b| *b as char).collect();
    let charset = regex::Regex::new(r#"(?i)charset=["']?([\w-]+)"#)
        .unwrap()
        .captures(content_type)
        .map(|c| c[1].to_string())
        .or_else(|| regex::Regex::new(r#"(?i)<meta[^>]+charset=["']?([\w-]+)"#).unwrap().captures(&sniff).map(|c| c[1].to_string()))
        .unwrap_or_else(|| "utf-8".to_string())
        .to_lowercase();
    let label = if charset == "gb2312" { "gbk" } else { charset.as_str() };
    match encoding_rs::Encoding::for_label(label.as_bytes()) {
        Some(enc) => enc.decode_without_bom_handling(bytes).0.into_owned(),
        None => encoding_rs::UTF_8.decode_without_bom_handling(bytes).0.into_owned(),
    }
}
