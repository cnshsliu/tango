//! Office containers ported from src/core/tools/office/{zip,xml,ooxml,index}.ts: a minimal
//! read-only ZIP reader (stored + deflate, zip64), the streaming OOXML tokenizer, and the
//! docx/pptx/xlsx text extractors. PDF/rtf/doc delegate to pdftotext/textutil like the TS.
use serde_json::Value;
use std::collections::BTreeMap;
use std::io::{Read, Write};

const MAX_ENTRY_BYTES: u64 = 200 * 1024 * 1024;
const U32: u64 = 0xffff_ffff;

#[derive(Clone)]
struct Entry {
    method: u16,
    flags: u16,
    offset: u64,
    comp_size: u64,
}

pub struct Zip {
    buf: Vec<u8>,
    entries: BTreeMap<String, Entry>,
}

fn u16le(b: &[u8], p: usize) -> u16 {
    u16::from_le_bytes([b[p], b[p + 1]])
}
fn u32le(b: &[u8], p: usize) -> u64 {
    u32::from_le_bytes([b[p], b[p + 1], b[p + 2], b[p + 3]]) as u64
}
fn u64le(b: &[u8], p: usize) -> u64 {
    u64::from_le_bytes(b[p..p + 8].try_into().unwrap())
}

impl Zip {
    pub fn new(buf: Vec<u8>) -> Result<Zip, String> {
        let eocd = find_eocd(&buf)?;
        let mut count = u16le(&buf, eocd + 10) as u64;
        let mut p = u32le(&buf, eocd + 16) as usize;
        if p as u64 == U32 || count == 0xffff {
            let loc = eocd as i64 - 20;
            if loc < 0 || u32le(&buf, loc as usize) != 0x0706_4b50 {
                return Err("corrupt zip (zip64 locator missing)".into());
            }
            let z64 = u64le(&buf, loc as usize + 8) as usize;
            if u32le(&buf, z64) != 0x0606_4b50 {
                return Err("corrupt zip (zip64 record)".into());
            }
            count = u64le(&buf, z64 + 32);
            p = u64le(&buf, z64 + 48) as usize;
        }
        let mut entries = BTreeMap::new();
        for _ in 0..count {
            if p + 46 > buf.len() || u32le(&buf, p) != 0x0201_4b50 {
                return Err("corrupt zip (central directory)".into());
            }
            let flags = u16le(&buf, p + 8);
            let method = u16le(&buf, p + 10);
            let mut comp_size = u32le(&buf, p + 20);
            let mut size = u32le(&buf, p + 24); // uncompressed size: parsed for the
            // zip64 walk, not stored — decompression bounds by comp_size + MAX_ENTRY_BYTES
            let name_len = u16le(&buf, p + 28) as usize;
            let extra_len = u16le(&buf, p + 30) as usize;
            let comment_len = u16le(&buf, p + 32) as usize;
            let mut offset = u32le(&buf, p + 42);
            let name = String::from_utf8_lossy(&buf[p + 46..p + 46 + name_len]).replace('\\', "/");
            if size == U32 || comp_size == U32 || offset == U32 {
                let mut e = p + 46 + name_len;
                let end = e + extra_len;
                while e + 4 <= end {
                    let step = 4 + u16le(&buf, e + 2) as usize;
                    if u16le(&buf, e) != 1 {
                        e += step;
                        continue;
                    }
                    let mut q = e + 4;
                    if size == U32 {
                        size = u64le(&buf, q);
                        q += 8;
                    }
                    if comp_size == U32 {
                        comp_size = u64le(&buf, q);
                        q += 8;
                    }
                    if offset == U32 {
                        offset = u64le(&buf, q);
                    }
                    break;
                }
            }
            entries.insert(
                name,
                Entry {
                    method,
                    flags,
                    offset,
                    comp_size,
                },
            );
            p += 46 + name_len + extra_len + comment_len;
        }
        Ok(Zip { buf, entries })
    }

    pub fn read(&self, name: &str) -> Result<Option<Vec<u8>>, String> {
        let e = match self.entries.get(name) {
            Some(e) => e.clone(),
            None => return Ok(None),
        };
        if e.flags & 1 != 0 {
            return Err(format!("{name} is encrypted"));
        }
        let off = e.offset as usize;
        if u32le(&self.buf, off) != 0x0403_4b50 {
            return Err(format!("corrupt zip (local header of {name})"));
        }
        let start =
            off + 30 + u16le(&self.buf, off + 26) as usize + u16le(&self.buf, off + 28) as usize;
        let data = &self.buf[start..start + e.comp_size as usize];
        match e.method {
            0 => Ok(Some(data.to_vec())),
            8 => {
                let mut out = Vec::new();
                flate2::read::DeflateDecoder::new(data)
                    .take(MAX_ENTRY_BYTES + 1)
                    .read_to_end(&mut out)
                    .map_err(|e| e.to_string())?;
                Ok(Some(out))
            }
            m => Err(format!("{name}: unsupported zip compression method {m}")),
        }
    }

    pub fn text(&self, name: &str) -> Result<Option<String>, String> {
        Ok(self.read(name)?.map(|b| {
            let s = String::from_utf8_lossy(&b).into_owned();
            s.strip_prefix('\u{feff}').unwrap_or(&s).to_string()
        }))
    }
}

fn find_eocd(buf: &[u8]) -> Result<usize, String> {
    if buf.len() < 22 {
        return Err("not a zip file".into());
    }
    let lo = buf.len().saturating_sub(65557);
    let mut i = buf.len() - 22;
    loop {
        if u32le(buf, i) == 0x0605_4b50 {
            return Ok(i);
        }
        if i == lo {
            break;
        }
        i -= 1;
    }
    Err("not a zip file".into())
}

// ---------- xml tokenizer ----------

#[derive(Clone, Debug, PartialEq)]
pub enum Token {
    Elem {
        kind: &'static str,
        name: String,
        attrs: String,
    },
    Text(String),
}

pub fn tokens(xml: &str) -> Vec<Token> {
    let b = xml.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < b.len() {
        if b[i] == b'<' {
            if xml[i..].starts_with("<!--") {
                if let Some(e) = xml[i + 4..].find("-->") {
                    i += 4 + e + 3;
                    continue;
                }
            }
            if xml[i..].starts_with("<![CDATA[") {
                if let Some(e) = xml[i + 9..].find("]]>") {
                    out.push(Token::Text(xml[i + 9..i + 9 + e].to_string()));
                    i += 9 + e + 3;
                    continue;
                }
            }
            if xml[i..].starts_with("<!") || xml[i..].starts_with("<?") {
                if let Some(e) = xml[i..].find('>') {
                    i += e + 1;
                    continue;
                }
            }
            // element
            let mut j = i + 1;
            let closing = j < b.len() && b[j] == b'/';
            if closing {
                j += 1;
            }
            let name_start = j;
            while j < b.len()
                && (b[j].is_ascii_alphanumeric()
                    || b[j] == b'_'
                    || b[j] == b'-'
                    || b[j] == b'.'
                    || b[j] == b':')
            {
                j += 1;
            }
            let full_name = &xml[name_start..j];
            let name = full_name
                .rsplit(':')
                .next()
                .unwrap_or(full_name)
                .to_string();
            // attrs until '>' respecting quotes
            let attr_start = j;
            let mut self_close = false;
            while j < b.len() {
                let c = b[j];
                if c == b'"' || c == b'\'' {
                    let q = c;
                    j += 1;
                    while j < b.len() && b[j] != q {
                        j += 1;
                    }
                    j += 1;
                    continue;
                }
                if c == b'>' {
                    self_close = j > attr_start && b[j - 1] == b'/';
                    break;
                }
                j += 1;
            }
            let attrs = xml[attr_start..j.min(b.len())]
                .trim_end_matches('/')
                .to_string();
            let kind = if closing {
                "close"
            } else if self_close {
                "self"
            } else {
                "open"
            };
            out.push(Token::Elem { kind, name, attrs });
            i = (j + 1).min(b.len());
        } else {
            let e = xml[i..].find('<').map(|x| i + x).unwrap_or(b.len());
            out.push(Token::Text(decode_xml(&xml[i..e])));
            i = e;
        }
    }
    out
}

pub fn attr(attrs: &str, name: &str) -> Option<String> {
    let re = regex::Regex::new(r#"(?:^|\s)(?:[\w.-]+:)?([\w.-]+)\s*=\s*(?:"([^"]*)"|'([^']*)')"#)
        .unwrap();
    for c in re.captures_iter(attrs) {
        if &c[1] == name {
            return Some(decode_xml(c.get(2).or(c.get(3)).unwrap().as_str()));
        }
    }
    None
}

pub fn rel_id(attrs: &str) -> Option<String> {
    // any prefixed :id attribute
    let re = regex::Regex::new(r#"(?:^|\s)[\w.-]+:id\s*=\s*(?:"([^"]*)"|'([^']*)')"#).unwrap();
    re.captures(attrs)
        .map(|c| c.get(1).or(c.get(2)).unwrap().as_str().to_string())
}

pub fn decode_xml(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let re = regex::Regex::new(r"&(#x[0-9a-fA-F]+|#\d+|\w+);").unwrap();
    re.replace_all(s, |c: &regex::Captures| {
        let e = &c[1];
        if !e.starts_with('#') {
            return match e {
                "amp" => "&".to_string(),
                "lt" => "<".to_string(),
                "gt" => ">".to_string(),
                "quot" => "\"".to_string(),
                "apos" => "'".to_string(),
                _ => c[0].to_string(),
            };
        }
        let cp = if e[1..].starts_with('x') || e[1..].starts_with('X') {
            u32::from_str_radix(&e[2..], 16).ok()
        } else {
            e[1..].parse::<u32>().ok()
        };
        match cp.and_then(char::from_u32) {
            Some(ch) => ch.to_string(),
            None => c[0].to_string(),
        }
    })
    .into_owned()
}

pub fn resolve_part(base_dir: &str, target: &str) -> String {
    let mut parts: Vec<&str> = if target.starts_with('/') {
        vec![]
    } else {
        base_dir.split('/').filter(|s| !s.is_empty()).collect()
    };
    for seg in target.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            parts.pop();
        } else {
            parts.push(seg);
        }
    }
    parts.join("/")
}

pub fn rels(xml: Option<&str>, base_dir: &str) -> BTreeMap<String, (String, String)> {
    let mut out = BTreeMap::new();
    let xml = match xml {
        Some(x) => x,
        None => return out,
    };
    for t in tokens(xml) {
        if let Token::Elem { name, attrs, .. } = t {
            if name != "Relationship" {
                continue;
            }
            let id = attr(&attrs, "Id");
            let target = attr(&attrs, "Target");
            if let (Some(id), Some(target)) = (id, target) {
                if attr(&attrs, "TargetMode").as_deref() == Some("External") {
                    continue;
                }
                out.insert(
                    id,
                    (
                        resolve_part(base_dir, &target),
                        attr(&attrs, "Type").unwrap_or_default(),
                    ),
                );
            }
        }
    }
    out
}

#[derive(Clone, Copy)]
pub struct Range {
    pub from: u64,
    pub to: u64,
}

pub fn parse_range(s: Option<&str>) -> Result<Option<Range>, String> {
    let s = match s {
        Some(s) if !s.is_empty() => s,
        _ => return Ok(None),
    };
    let re = regex::Regex::new(r"^\s*(\d+)\s*(?:-\s*(\d*)\s*)?$").unwrap();
    let c = re
        .captures(s)
        .ok_or_else(|| format!("bad range \"{s}\" (expected e.g. \"3\" or \"3-10\" or \"3-\")"))?;
    let from: u64 = c[1].parse().unwrap();
    let to = match c.get(2) {
        None => from,
        Some(m) if m.as_str().is_empty() => u64::MAX,
        Some(m) => m.as_str().parse().unwrap(),
    };
    if from < 1 || to < from {
        return Err(format!("bad range \"{s}\""));
    }
    Ok(Some(Range { from, to }))
}

fn in_range(n: u64, r: Option<Range>) -> bool {
    r.map(|r| n >= r.from && n <= r.to).unwrap_or(true)
}

// ---------- docx ----------

fn heading_levels(styles: Option<&str>) -> BTreeMap<String, u32> {
    let mut out = BTreeMap::new();
    let styles = match styles {
        Some(s) => s,
        None => return out,
    };
    let mut id: Option<String> = None;
    for t in tokens(styles) {
        if let Token::Elem { kind, name, attrs } = t {
            if name == "style" && kind == "open" {
                id = attr(&attrs, "styleId");
            } else if name == "name" && id.is_some() {
                let nm = attr(&attrs, "val").unwrap_or_default().to_lowercase();
                let re = regex::Regex::new(r"^(?:heading|标题)\s*(\d)$").unwrap();
                if let Some(c) = re.captures(&nm) {
                    out.insert(id.clone().unwrap(), c[1].parse().unwrap());
                } else if nm == "title" || nm == "标题" {
                    out.insert(id.clone().unwrap(), 1);
                }
            }
        }
    }
    out
}

fn table_to_markdown(rows: &[Vec<String>]) -> String {
    if rows.is_empty() {
        return String::new();
    }
    let width = rows.iter().map(|r| r.len()).max().unwrap();
    let pad = |r: &Vec<String>| {
        let cells: Vec<String> = (0..width)
            .map(|i| r.get(i).cloned().unwrap_or_default())
            .collect();
        format!("| {} |", cells.join(" | "))
    };
    let mut lines = vec![pad(&rows[0]), format!("|{}", " --- |".repeat(width))];
    for r in &rows[1..] {
        lines.push(pad(r));
    }
    lines.join("\n")
}

pub fn docx_to_text(zip: &Zip) -> Result<String, String> {
    let xml = zip
        .text("word/document.xml")?
        .ok_or("not a .docx (word/document.xml missing)")?;
    let levels = heading_levels(zip.text("word/styles.xml")?.as_deref());
    let mut out: Vec<String> = Vec::new();
    struct Tbl {
        rows: Vec<Vec<String>>,
        row: Vec<String>,
        cell: Vec<String>,
    }
    let mut tables: Vec<Tbl> = Vec::new();
    let mut para = String::new();
    let mut level: u32 = 0;
    let mut list_depth: i32 = -1;
    let mut in_text = false;
    let mut skip: u32 = 0;
    for t in tokens(&xml) {
        match t {
            Token::Text(s) => {
                if in_text && skip == 0 {
                    para.push_str(&s);
                }
                continue;
            }
            Token::Elem { kind, name, attrs } => {
                if name == "Fallback" || name == "del" {
                    if kind == "open" {
                        skip += 1;
                    } else if kind == "close" {
                        skip = skip.saturating_sub(1);
                    }
                    continue;
                }
                if skip > 0 {
                    continue;
                }
                if name == "t" {
                    in_text = kind == "open";
                } else if name == "p" && kind == "close" {
                    let s = para.trim_end_matches([' ', '\t']).to_string();
                    para.clear();
                    if let Some(tbl) = tables.last_mut() {
                        if !s.trim().is_empty() {
                            tbl.cell.push(s.trim().to_string());
                        }
                    } else if !s.trim().is_empty() {
                        let prefix = if level > 0 {
                            format!("{} ", "#".repeat(level as usize))
                        } else if list_depth >= 0 {
                            format!("{}- ", "  ".repeat(list_depth as usize))
                        } else {
                            String::new()
                        };
                        out.push(format!("{prefix}{s}"));
                    }
                    level = 0;
                    list_depth = -1;
                } else if name == "tab" && kind == "self" {
                    para.push('\t');
                } else if (name == "br" || name == "cr") && kind == "self" {
                    para.push('\n');
                } else if name == "pStyle" {
                    level = levels
                        .get(&attr(&attrs, "val").unwrap_or_default())
                        .copied()
                        .unwrap_or(0);
                } else if name == "ilvl" {
                    list_depth = attr(&attrs, "val")
                        .and_then(|v| v.parse().ok())
                        .unwrap_or(0);
                } else if name == "numPr" && kind != "close" && list_depth < 0 {
                    list_depth = 0;
                } else if name == "tbl" && kind == "open" {
                    tables.push(Tbl {
                        rows: vec![],
                        row: vec![],
                        cell: vec![],
                    });
                } else if name == "tc" && kind == "close" {
                    if let Some(tbl) = tables.last_mut() {
                        let joined = tbl.cell.join(" / ").replace('|', "\\|").replace('\n', " ");
                        tbl.row.push(joined);
                        tbl.cell.clear();
                    }
                } else if name == "tr" && kind == "close" {
                    if let Some(tbl) = tables.last_mut() {
                        let row = std::mem::take(&mut tbl.row);
                        tbl.rows.push(row);
                    }
                } else if name == "tbl" && kind == "close" {
                    if let Some(tbl) = tables.pop() {
                        let md = table_to_markdown(&tbl.rows);
                        if let Some(parent) = tables.last_mut() {
                            parent.cell.push(
                                tbl.rows
                                    .iter()
                                    .map(|r| r.join(" ; "))
                                    .collect::<Vec<_>>()
                                    .join(" // "),
                            );
                        } else if !md.is_empty() {
                            out.push(md);
                        }
                    }
                }
            }
        }
    }
    Ok(out.join("\n\n"))
}

// ---------- pptx ----------

fn drawing_text(xml: &str) -> String {
    let mut lines: Vec<String> = Vec::new();
    let mut para = String::new();
    let mut in_text = false;
    let mut skip: u32 = 0;
    for t in tokens(xml) {
        match t {
            Token::Text(s) => {
                if in_text && skip == 0 {
                    para.push_str(&s);
                }
            }
            Token::Elem { kind, name, .. } => {
                if name == "fld" || name == "Fallback" {
                    if kind == "open" {
                        skip += 1;
                    } else if kind == "close" {
                        skip = skip.saturating_sub(1);
                    }
                } else if name == "t" {
                    in_text = kind == "open";
                } else if name == "br" && kind == "self" {
                    para.push('\n');
                } else if name == "p" && kind == "close" {
                    if !para.trim().is_empty() {
                        lines.push(para.trim().to_string());
                    }
                    para.clear();
                }
            }
        }
    }
    lines.join("\n")
}

pub fn pptx_to_text(zip: &Zip, slides: Option<Range>) -> Result<String, String> {
    let pres = zip
        .text("ppt/presentation.xml")?
        .ok_or("not a .pptx (ppt/presentation.xml missing)")?;
    let pres_rels = rels(
        zip.text("ppt/_rels/presentation.xml.rels")?.as_deref(),
        "ppt",
    );
    let mut paths: Vec<String> = Vec::new();
    for t in tokens(&pres) {
        if let Token::Elem { name, attrs, .. } = t {
            if name == "sldId" {
                if let Some(id) = rel_id(&attrs) {
                    if let Some((target, _)) = pres_rels.get(&id) {
                        paths.push(target.clone());
                    }
                }
            }
        }
    }
    let mut out = vec![format!("({} slides)", paths.len())];
    for (i, path) in paths.iter().enumerate() {
        if !in_range(i as u64 + 1, slides) {
            continue;
        }
        let dir = &path[..path.rfind('/').unwrap_or(0)];
        let file = &path[path.rfind('/').map(|x| x + 1).unwrap_or(0)..];
        let xml = zip.text(path)?.unwrap_or_default();
        let body = drawing_text(&xml);
        let pics = xml.matches("<p:pic>").count();
        let fallback = if pics > 0 {
            format!("(no text; {pics} image{})", if pics > 1 { "s" } else { "" })
        } else {
            "(no text)".to_string()
        };
        let mut section = format!(
            "--- slide {} ---\n{}",
            i + 1,
            if body.is_empty() { fallback } else { body }
        );
        for (_, (target, ty)) in rels(
            zip.text(&format!("{dir}/_rels/{file}.rels"))?.as_deref(),
            dir,
        ) {
            if !ty.ends_with("/notesSlide") {
                continue;
            }
            let notes = drawing_text(&zip.text(&target)?.unwrap_or_default());
            if !notes.is_empty() {
                section.push_str(&format!("\n[notes]\n{notes}"));
            }
        }
        out.push(section);
    }
    Ok(out.join("\n\n"))
}

// ---------- xlsx ----------

fn date_styles(styles: Option<&str>) -> Vec<Option<&'static str>> {
    let mut out = Vec::new();
    let styles = match styles {
        Some(s) => s,
        None => return out,
    };
    let builtin_date = [14, 15, 16, 17, 22, 27, 30, 36, 50, 57];
    let time_fmts = [18, 19, 20, 21, 45, 46, 47];
    let mut custom: BTreeMap<i64, String> = BTreeMap::new();
    let mut in_cell_xfs = false;
    for t in tokens(styles) {
        if let Token::Elem { kind, name, attrs } = t {
            if name == "numFmt" {
                custom.insert(
                    attr(&attrs, "numFmtId")
                        .and_then(|v| v.parse().ok())
                        .unwrap_or(0),
                    attr(&attrs, "formatCode").unwrap_or_default(),
                );
            } else if name == "cellXfs" {
                in_cell_xfs = kind == "open";
            } else if name == "xf" && in_cell_xfs && kind != "close" {
                let id: i64 = attr(&attrs, "numFmtId")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0);
                let code = regex::Regex::new(r#""[^"]*"|\[[^\]]*\]|\\."#)
                    .unwrap()
                    .replace_all(custom.get(&id).map(|s| s.as_str()).unwrap_or(""), "")
                    .to_lowercase();
                let kind = if time_fmts.contains(&id)
                    || (custom.contains_key(&id)
                        && regex::Regex::new("[hs]").unwrap().is_match(&code)
                        && !regex::Regex::new("[yd]").unwrap().is_match(&code))
                {
                    Some("time")
                } else if builtin_date.contains(&id)
                    || regex::Regex::new("[yd]").unwrap().is_match(&code)
                    || regex::Regex::new("m").unwrap().is_match(&code)
                {
                    Some("date")
                } else {
                    None
                };
                out.push(kind);
            }
        }
    }
    out
}

fn serial_to_iso(v: f64, kind: &str, date1904: bool) -> String {
    let ms = ((v + if date1904 { 1462.0 } else { 0.0 } - 25569.0) * 86400000.0).round() as i64;
    let secs = ms.div_euclid(1000);
    let millis = ms.rem_euclid(1000);
    let (y, mo, d) = civil_from_days(secs.div_euclid(86400));
    let sec_of_day = secs.rem_euclid(86400);
    let iso = format!(
        "{y:04}-{mo:02}-{d:02}T{:02}:{:02}:{:02}.{:03}Z",
        sec_of_day / 3600,
        (sec_of_day % 3600) / 60,
        sec_of_day % 60,
        millis
    );
    if kind == "time" && v < 1.0 {
        return iso[11..19].to_string();
    }
    if iso.ends_with("T00:00:00.000Z") {
        iso[..10].to_string()
    } else {
        iso[..19].replace('T', " ")
    }
}

fn col_index(ref_: &str) -> usize {
    let letters: String = ref_.chars().take_while(|c| !c.is_ascii_digit()).collect();
    let mut n: usize = 0;
    for ch in letters.chars() {
        n = n * 26 + (ch.to_ascii_uppercase() as usize - 64);
    }
    n.saturating_sub(1)
}

fn shared_strings(xml: Option<&str>) -> Vec<String> {
    let mut out = Vec::new();
    let xml = match xml {
        Some(x) => x,
        None => return out,
    };
    let mut cur = String::new();
    let mut in_text = false;
    let mut phonetic: i32 = 0;
    for t in tokens(xml) {
        match t {
            Token::Text(s) => {
                if in_text && phonetic == 0 {
                    cur.push_str(&s);
                }
            }
            Token::Elem { kind, name, .. } => {
                if name == "rPh" {
                    phonetic += if kind == "open" {
                        1
                    } else if kind == "close" {
                        -1
                    } else {
                        0
                    };
                } else if name == "t" {
                    in_text = kind == "open";
                } else if name == "si" && kind == "close" {
                    out.push(std::mem::take(&mut cur));
                } else if name == "si" && kind == "self" {
                    out.push(String::new());
                }
            }
        }
    }
    out
}

pub fn xlsx_to_text(zip: &Zip, sheet: Option<&str>, rows: Option<Range>) -> Result<String, String> {
    let wb = zip
        .text("xl/workbook.xml")?
        .ok_or("not a .xlsx (xl/workbook.xml missing)")?;
    let wb_rels = rels(zip.text("xl/_rels/workbook.xml.rels")?.as_deref(), "xl");
    let mut sheets: Vec<(String, String, bool)> = Vec::new();
    let mut date1904 = false;
    for t in tokens(&wb) {
        if let Token::Elem { name, attrs, .. } = t {
            if name == "workbookPr" {
                date1904 = matches!(
                    attr(&attrs, "date1904").as_deref(),
                    Some("1") | Some("true")
                );
            }
            if name != "sheet" {
                continue;
            }
            if let Some(id) = rel_id(&attrs) {
                if let Some((target, _)) = wb_rels.get(&id) {
                    sheets.push((
                        attr(&attrs, "name").unwrap_or_else(|| "?".into()),
                        target.clone(),
                        attr(&attrs, "state")
                            .map(|s| s.contains("hidden"))
                            .unwrap_or(false),
                    ));
                }
            }
        }
    }
    let strings = shared_strings(zip.text("xl/sharedStrings.xml")?.as_deref());
    let styles = date_styles(zip.text("xl/styles.xml")?.as_deref());
    let chosen: Vec<&(String, String, bool)> = match sheet {
        Some(s) if !s.is_empty() => {
            let n: usize = if s.chars().all(|c| c.is_ascii_digit()) {
                s.parse().unwrap_or(0)
            } else {
                0
            };
            let c: Vec<_> = sheets
                .iter()
                .enumerate()
                .filter(|(i, sh)| sh.0 == s || i + 1 == n)
                .map(|(_, sh)| sh)
                .collect();
            if c.is_empty() {
                return Err(format!(
                    "no sheet \"{s}\". Sheets: {}",
                    sheets
                        .iter()
                        .map(|s| s.0.clone())
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
            c
        }
        _ => sheets.iter().collect(),
    };
    let mut out = vec![format!(
        "Sheets: {}",
        sheets
            .iter()
            .enumerate()
            .map(|(i, s)| format!("{}. {}{}", i + 1, s.0, if s.2 { " (hidden)" } else { "" }))
            .collect::<Vec<_>>()
            .join(", ")
    )];
    for (name, path, _) in chosen {
        let range = rows.unwrap_or(Range { from: 1, to: 500 });
        let mut lines: Vec<String> = Vec::new();
        let mut total = 0u64;
        let mut row_num: u64 = 0;
        let mut row: Vec<String> = Vec::new();
        let mut cell_col = 0usize;
        let mut cell_type = String::new();
        let mut cell_style: usize = 0;
        let mut cell_value = String::new();
        let mut in_value = false;
        for t in tokens(&zip.text(path)?.unwrap_or_default()) {
            match t {
                Token::Text(s) => {
                    if in_value {
                        cell_value.push_str(&s);
                    }
                }
                Token::Elem { kind, name, attrs } => {
                    if name == "row" && kind != "close" {
                        row_num = attr(&attrs, "r")
                            .and_then(|v| v.parse().ok())
                            .unwrap_or(row_num + 1);
                        row.clear();
                    } else if name == "c" && kind != "close" {
                        let ref_ = attr(&attrs, "r");
                        cell_col = ref_.map(|r| col_index(&r)).unwrap_or(row.len());
                        cell_type = attr(&attrs, "t").unwrap_or_else(|| "n".into());
                        cell_style = attr(&attrs, "s").and_then(|v| v.parse().ok()).unwrap_or(0);
                        cell_value.clear();
                    } else if name == "v" || name == "t" {
                        in_value = kind == "open";
                    } else if name == "c" && kind == "close" {
                        let mut v = cell_value.clone();
                        if cell_type == "s" {
                            v = strings
                                .get(v.parse::<usize>().unwrap_or(usize::MAX))
                                .cloned()
                                .unwrap_or_default();
                        } else if cell_type == "b" {
                            v = if v == "1" {
                                "TRUE".into()
                            } else {
                                "FALSE".into()
                            };
                        } else if cell_type == "n" && !v.is_empty() {
                            if let Some(k) = styles.get(cell_style).copied().flatten() {
                                v = serial_to_iso(v.parse().unwrap_or(0.0), k, date1904);
                            } else if regex::Regex::new("[.eE]").unwrap().is_match(&v) {
                                if let Ok(n) = v.parse::<f64>() {
                                    v = precision15(n);
                                }
                            }
                        }
                        let v = v.replace("\r\n", " ").replace('\n', " ").replace('\t', " ");
                        if cell_col >= row.len() {
                            row.resize(cell_col + 1, String::new());
                        }
                        row[cell_col] = v;
                    } else if name == "row" && (kind == "close" || kind == "self") {
                        if !row.iter().any(|v| !v.is_empty()) {
                            continue;
                        }
                        total += 1;
                        if in_range(row_num, Some(range)) {
                            lines.push(format!("{row_num}\t{}", row.join("\t")));
                        }
                    }
                }
            }
        }
        let shown = lines.len();
        let note = if total > shown as u64 {
            format!(" (showing {shown} of {total} non-empty rows; use rows=\"a-b\" for more)")
        } else {
            String::new()
        };
        out.push(format!(
            "## {name}{note}\n{}",
            if lines.is_empty() {
                "(empty)".to_string()
            } else {
                lines.join("\n")
            }
        ));
    }
    Ok(out.join("\n\n"))
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// String(Number(v.toPrecision(15))) — 15 significant digits, then shortest round-trip.
fn precision15(n: f64) -> String {
    if !n.is_finite() {
        return format!("{n}");
    }
    let p = format!("{:.14e}", n);
    match p.parse::<f64>() {
        Ok(v) => format!("{v}"),
        Err(_) => format!("{n}"),
    }
}

// ---------- dispatch (office/index.ts officeText) ----------

const MAX_FILE_BYTES: u64 = 50 * 1024 * 1024;

fn run_cmd(cmd: &str, args: &[&str], cwd: &str) -> (i32, String, String) {
    match std::process::Command::new(cmd)
        .args(args)
        .current_dir(cwd)
        .output()
    {
        Ok(o) => (
            o.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&o.stdout).into_owned(),
            String::from_utf8_lossy(&o.stderr).into_owned(),
        ),
        Err(_) => (-1, String::new(), String::new()),
    }
}

fn pdf_text(path: &str, range: Option<Range>, cwd: &str) -> Result<String, String> {
    let first = range.map(|r| r.from).unwrap_or(1);
    let last = range.map(|r| r.to).unwrap_or(u64::MAX);
    let first_s = first.to_string();
    let mut args = vec!["-layout", "-enc", "UTF-8", "-f", &first_s];
    let last_s = last.to_string();
    if last != u64::MAX {
        args.push("-l");
        args.push(&last_s);
    }
    args.push(path);
    args.push("-");
    let (code, out, err) = run_cmd("pdftotext", &args, cwd);
    let (pages, total, engine) = if code == 0 {
        let mut pages: Vec<String> = out.split('\u{c}').map(|s| s.to_string()).collect();
        if pages.last().map(|p| p.trim().is_empty()).unwrap_or(false) {
            pages.pop();
        }
        let (_, info, _) = run_cmd("pdfinfo", &[path], cwd);
        let total = regex::Regex::new(r"(?m)^Pages:\s+(\d+)")
            .unwrap()
            .captures(&info)
            .and_then(|c| c[1].parse::<u64>().ok());
        (pages, total, "pdftotext".to_string())
    } else if regex::Regex::new("(?i)password|encrypt")
        .unwrap()
        .is_match(&err)
    {
        return Err("PDF is password-protected".into());
    } else {
        return Err(format!(
            "pdftotext not available ({}). Install poppler-utils.",
            if err.trim().is_empty() {
                "not installed"
            } else {
                err.trim()
            }
        ));
    };
    let chars: usize = pages
        .iter()
        .map(|p| p.chars().filter(|c| !c.is_whitespace()).count())
        .sum();
    let showing = range
        .map(|r| format!(", showing {}-{}", first, r.to.min(total.unwrap_or(last))))
        .unwrap_or_default();
    let header = format!(
        "(PDF, {} pages{showing}; via {engine})",
        total.map(|t| t.to_string()).unwrap_or_else(|| "?".into())
    );
    if chars < 20 * pages.len().max(1) {
        return Ok(format!("{header}\nThis PDF has little or no text layer ({chars} characters over {} pages). It is probably scanned images; OCR is needed to read it.", pages.len()));
    }
    let body: Vec<String> = pages
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let trimmed = regex::Regex::new(r"(?m)[ \t]+$")
                .unwrap()
                .replace_all(p, "");
            let collapsed = regex::Regex::new(r"\n{3,}")
                .unwrap()
                .replace_all(&trimmed, "\n\n");
            format!("--- page {} ---\n{}", first + i as u64, collapsed.trim())
        })
        .collect();
    Ok(std::iter::once(header)
        .chain(body)
        .collect::<Vec<_>>()
        .join("\n\n"))
}

pub fn office_text(
    path: &str,
    pages: Option<&str>,
    sheet: Option<&str>,
    rows: Option<&str>,
    cwd: &str,
) -> Result<String, String> {
    let ext = std::path::Path::new(path)
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy().to_lowercase()))
        .unwrap_or_default();
    let size = std::fs::metadata(path)
        .map(|m| m.len())
        .map_err(|e| crate::tools::node_err(&e, "stat", path))?;
    if size > MAX_FILE_BYTES {
        return Err(format!(
            "file is {} MB, over the {} MB limit",
            (size as f64 / 1e6).round(),
            MAX_FILE_BYTES / 1_000_000
        ));
    }
    match ext.as_str() {
        ".pdf" => pdf_text(path, parse_range(pages)?, cwd),
        ".docx" | ".docm" => {
            docx_to_text(&Zip::new(std::fs::read(path).map_err(|e| e.to_string())?)?)
        }
        ".xlsx" | ".xlsm" => xlsx_to_text(
            &Zip::new(std::fs::read(path).map_err(|e| e.to_string())?)?,
            sheet,
            parse_range(rows)?,
        ),
        ".pptx" | ".pptm" => pptx_to_text(
            &Zip::new(std::fs::read(path).map_err(|e| e.to_string())?)?,
            parse_range(pages)?,
        ),
        ".doc" | ".rtf" | ".odt" | ".wps" => {
            if !cfg!(target_os = "macos") {
                return Err(format!(
                    "{ext} needs macOS textutil; convert to .docx first"
                ));
            }
            let (code, out, err) = run_cmd("textutil", &["-convert", "txt", "-stdout", path], cwd);
            if code != 0 {
                return Err(format!("textutil failed: {}", err.trim()));
            }
            Ok(out)
        }
        ".xls" | ".ppt" => Err(format!(
            "old binary {ext} is not supported; save it as {ext}x and retry"
        )),
        _ => Err(format!(
            "unsupported file type \"{ext}\". Supported: pdf, docx, xlsx, pptx, doc, rtf, odt"
        )),
    }
}

pub fn office_read_tool(
    cwd: &str,
    path: &str,
    pages: Option<&str>,
    sheet: Option<&str>,
    rows: Option<&str>,
) -> Value {
    let p = std::path::Path::new(path);
    let full = if p.is_absolute() {
        path.to_string()
    } else {
        std::path::Path::new(cwd)
            .join(path)
            .to_string_lossy()
            .into_owned()
    };
    match office_text(&full, pages, sheet, rows, cwd) {
        Ok(t) => crate::tools::text(crate::tools::truncate(&t, crate::tools::MAX_OUTPUT)),
        Err(e) => crate::tools::error(format!("office_read failed: {e}")),
    }
}

// ---------- write (zip-write / docx-write / xlsx-write) ----------

fn crc32(buf: &[u8]) -> u32 {
    let mut table = [0u32; 256];
    for (n, t) in table.iter_mut().enumerate() {
        let mut c = n as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 {
                0xedb8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
        }
        *t = c;
    }
    let mut c = 0xffff_ffffu32;
    for b in buf {
        c = table[((c ^ *b as u32) & 0xff) as usize] ^ (c >> 8);
    }
    c ^ 0xffff_ffff
}

const DOS_TIME: u16 = 0;
const DOS_DATE: u16 = ((2026 - 1980) << 9) | (1 << 5) | 1;

pub fn zip_write(files: &[(String, String)]) -> Vec<u8> {
    let mut locals: Vec<u8> = Vec::new();
    let mut central: Vec<u8> = Vec::new();
    let mut offset: u32 = 0;
    for (name, body) in files {
        let raw = body.as_bytes();
        let mut enc = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::new(9));
        enc.write_all(raw).unwrap();
        let data = enc.finish().unwrap();
        let n = name.as_bytes();
        let crc = crc32(raw);
        let mut lh = vec![0u8; 30];
        lh[0..4].copy_from_slice(&0x0403_4b50u32.to_le_bytes());
        lh[4..6].copy_from_slice(&20u16.to_le_bytes());
        lh[6..8].copy_from_slice(&0x0800u16.to_le_bytes());
        lh[8..10].copy_from_slice(&8u16.to_le_bytes());
        lh[10..12].copy_from_slice(&DOS_TIME.to_le_bytes());
        lh[12..14].copy_from_slice(&DOS_DATE.to_le_bytes());
        lh[14..18].copy_from_slice(&crc.to_le_bytes());
        lh[18..22].copy_from_slice(&(data.len() as u32).to_le_bytes());
        lh[22..26].copy_from_slice(&(raw.len() as u32).to_le_bytes());
        lh[26..28].copy_from_slice(&(n.len() as u16).to_le_bytes());
        locals.extend_from_slice(&lh);
        locals.extend_from_slice(n);
        locals.extend_from_slice(&data);
        let mut ch = vec![0u8; 46];
        ch[0..4].copy_from_slice(&0x0201_4b50u32.to_le_bytes());
        ch[4..6].copy_from_slice(&20u16.to_le_bytes());
        ch[6..8].copy_from_slice(&20u16.to_le_bytes());
        ch[8..10].copy_from_slice(&0x0800u16.to_le_bytes());
        ch[10..12].copy_from_slice(&8u16.to_le_bytes());
        ch[12..14].copy_from_slice(&DOS_TIME.to_le_bytes());
        ch[14..16].copy_from_slice(&DOS_DATE.to_le_bytes());
        ch[16..20].copy_from_slice(&crc.to_le_bytes());
        ch[20..24].copy_from_slice(&(data.len() as u32).to_le_bytes());
        ch[24..28].copy_from_slice(&(raw.len() as u32).to_le_bytes());
        ch[28..30].copy_from_slice(&(n.len() as u16).to_le_bytes());
        ch[42..46].copy_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(&ch);
        central.extend_from_slice(n);
        offset += 30 + n.len() as u32 + data.len() as u32;
    }
    let cd_len = central.len() as u32;
    let mut end = vec![0u8; 22];
    end[0..4].copy_from_slice(&0x0605_4b50u32.to_le_bytes());
    end[8..10].copy_from_slice(&(files.len() as u16).to_le_bytes());
    end[10..12].copy_from_slice(&(files.len() as u16).to_le_bytes());
    end[12..16].copy_from_slice(&cd_len.to_le_bytes());
    end[16..20].copy_from_slice(&offset.to_le_bytes());
    locals.extend_from_slice(&central);
    locals.extend_from_slice(&end);
    locals
}

pub fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

pub fn sanitize(s: &str) -> String {
    s.chars()
        .filter(|c| !matches!(*c as u32, 0x00..=0x08 | 0x0b | 0x0c | 0x0e..=0x1f))
        .collect()
}

const W_NS: &str = "xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\"";

fn runs(text: &str) -> String {
    let re = regex::Regex::new(r"\*\*([^*]+)\*\*|`([^`]+)`|\*([^*]+)\*").unwrap();
    let mut parts: Vec<String> = Vec::new();
    let mut last = 0usize;
    let push = |parts: &mut Vec<String>, t: &str, props: &str| {
        if t.is_empty() {
            return;
        }
        parts.push(format!(
            "<w:r>{}<w:t xml:space=\"preserve\">{}</w:t></w:r>",
            if props.is_empty() {
                String::new()
            } else {
                format!("<w:rPr>{props}</w:rPr>")
            },
            esc(t)
        ));
    };
    for m in re.captures_iter(text) {
        let m0 = m.get(0).unwrap();
        push(&mut parts, &text[last..m0.start()], "");
        if let Some(g) = m.get(1) {
            push(&mut parts, g.as_str(), "<w:b/>");
        } else if let Some(g) = m.get(2) {
            push(&mut parts, g.as_str(), "<w:rStyle w:val=\"Code\"/>");
        } else if let Some(g) = m.get(3) {
            push(&mut parts, g.as_str(), "<w:i/>");
        }
        last = m0.end();
    }
    push(&mut parts, &text[last..], "");
    if parts.is_empty() {
        "<w:r><w:t xml:space=\"preserve\"></w:t></w:r>".to_string()
    } else {
        parts.join("")
    }
}

fn para(text: &str, style: Option<&str>, list_indent: Option<usize>) -> String {
    let mut pr: Vec<String> = Vec::new();
    if let Some(s) = style {
        pr.push(format!("<w:pStyle w:val=\"{s}\"/>"));
    }
    if let Some(l) = list_indent {
        pr.push(format!(
            "<w:numPr><w:ilvl w:val=\"{}\"/><w:numId w:val=\"1\"/></w:numPr>",
            l.min(8)
        ));
    }
    format!(
        "<w:p>{}{}</w:p>",
        if pr.is_empty() {
            String::new()
        } else {
            format!("<w:pPr>{}</w:pPr>", pr.join(""))
        },
        runs(text)
    )
}

fn split_row(line: &str) -> Vec<String> {
    let l = line.strip_prefix('|').unwrap_or(line);
    let l = regex::Regex::new(r"\|\s*$").unwrap().replace(l, "");
    let mut cells: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut prev_backslash = false;
    for ch in l.chars() {
        if ch == '|' && !prev_backslash {
            cells.push(cur.replace("\\|", "|").trim().to_string());
            cur.clear();
        } else {
            cur.push(ch);
        }
        prev_backslash = ch == '\\';
    }
    cells.push(cur.replace("\\|", "|").trim().to_string());
    cells
}

fn docx_table(rows: &[Vec<String>]) -> String {
    let grid = rows[0].len();
    let trs: String = rows
        .iter()
        .enumerate()
        .map(|(i, cells)| {
            let tcs: String = (0..grid)
                .map(|c| {
                    let cell = cells.get(c).cloned().unwrap_or_default();
                    format!(
                        "<w:tc><w:tcPr><w:tcW w:w=\"0\" w:type=\"auto\"/></w:tcPr>{}</w:tc>",
                        para(&cell, if i == 0 { Some("TableHeader") } else { None }, None)
                    )
                })
                .collect();
            format!("<w:tr>{tcs}</w:tr>")
        })
        .collect();
    format!("<w:tbl><w:tblPr><w:tblStyle w:val=\"TableGrid\"/><w:tblW w:w=\"0\" w:type=\"auto\"/></w:tblPr>{trs}</w:tbl>")
}

pub fn text_to_docx(text: &str) -> Vec<u8> {
    let mut body: Vec<String> = Vec::new();
    let san = sanitize(text);
    let lines: Vec<&str> = san.split("\r\n").flat_map(|s| s.split('\n')).collect();
    let mut i = 0usize;
    while i < lines.len() {
        let line = lines[i];
        if line.trim().is_empty() {
            i += 1;
            continue;
        }
        if line.starts_with("```") {
            let mut code: Vec<&str> = Vec::new();
            while i + 1 < lines.len() && !lines[i + 1].starts_with("```") {
                i += 1;
                code.push(lines[i]);
            }
            i += 1;
            for c in code {
                body.push(para(if c.is_empty() { " " } else { c }, Some("Code"), None));
            }
            i += 1;
            continue;
        }
        if let Some(h) = regex::Regex::new(r"^(#{1,6})\s+(.*)$")
            .unwrap()
            .captures(line)
        {
            body.push(para(&h[2], Some(&format!("Heading{}", h[1].len())), None));
            i += 1;
            continue;
        }
        if regex::Regex::new(r"^\s*\|").unwrap().is_match(line)
            && i + 1 < lines.len()
            && regex::Regex::new(r"^\s*\|[\s:|-]+\|?\s*$")
                .unwrap()
                .is_match(lines[i + 1])
        {
            let mut rows = vec![split_row(line)];
            i += 2;
            while i < lines.len() && regex::Regex::new(r"^\s*\|").unwrap().is_match(lines[i]) {
                rows.push(split_row(lines[i]));
                i += 1;
            }
            body.push(docx_table(&rows));
            body.push("<w:p/>".to_string());
            continue;
        }
        if let Some(li) = regex::Regex::new(r"^(\s*)([-*+]|\d+[.)])\s+(.*)$")
            .unwrap()
            .captures(line)
        {
            body.push(para(&li[3], Some("ListParagraph"), Some(li[1].len() / 2)));
            i += 1;
            continue;
        }
        body.push(para(
            &regex::Regex::new(r"^(?:---+|\*\*\*+)$")
                .unwrap()
                .replace(line, "⁘"),
            None,
            None,
        ));
        i += 1;
    }
    if body.is_empty() {
        body.push("<w:p/>".to_string());
    }
    let style = |id: &str, name: &str, based: &str, extra: &str| {
        format!(
            "<w:style w:type=\"paragraph\" w:styleId=\"{id}\"><w:name w:val=\"{name}\"/>{}<w:pPr><w:keepNext/></w:pPr>{extra}</w:style>",
            if based != id { format!("<w:basedOn w:val=\"{based}\"/>") } else { String::new() }
        )
    };
    let headings: String = (1..=6)
        .map(|n| {
            style(
                &format!("Heading{n}"),
                &format!("heading {n}"),
                "Normal",
                &format!("<w:rPr><w:b/><w:sz w:val=\"{}\"/></w:rPr>", 36 - n * 3),
            )
        })
        .collect();
    let lvls: String = (0..9)
        .map(|l| format!("<w:lvl w:ilvl=\"{l}\"><w:start w:val=\"1\"/><w:numFmt w:val=\"bullet\"/><w:lvlText w:val=\"•\"/><w:lvlJc w:val=\"left\"/><w:pPr><w:ind w:left=\"{}\" w:hanging=\"213\"/></w:pPr></w:lvl>", (l + 1) * 425))
        .collect();
    let styles = format!(
        "<w:styles {W_NS}>\n    <w:style w:type=\"paragraph\" w:default=\"1\" w:styleId=\"Normal\"><w:name w:val=\"Normal\"/><w:pPr><w:spacing w:after=\"120\"/></w:pPr><w:rPr><w:rFonts w:ascii=\"Calibri\" w:eastAsia=\"微软雅黑\"/><w:sz w:val=\"22\"/></w:rPr></w:style>\n    {headings}\n    {}{}\n    <w:style w:type=\"paragraph\" w:styleId=\"Code\"><w:name w:val=\"Code\"/><w:basedOn w:val=\"Normal\"/><w:rPr><w:rFonts w:ascii=\"Menlo\" w:eastAsia=\"Menlo\"/><w:sz w:val=\"20\"/></w:rPr></w:style>\n    <w:style w:type=\"character\" w:styleId=\"Code\"><w:name w:val=\"Code Char\"/><w:rPr><w:rFonts w:ascii=\"Menlo\"/><w:sz w:val=\"20\"/></w:rPr></w:style>\n    <w:style w:type=\"table\" w:styleId=\"TableGrid\"><w:name w:val=\"Table Grid\"/><w:tblPr><w:tblBorders><w:top w:val=\"single\" w:sz=\"4\" w:color=\"999999\"/><w:left w:val=\"single\" w:sz=\"4\" w:color=\"999999\"/><w:bottom w:val=\"single\" w:sz=\"4\" w:color=\"999999\"/><w:right w:val=\"single\" w:sz=\"4\" w:color=\"999999\"/><w:insideH w:val=\"single\" w:sz=\"4\" w:color=\"999999\"/><w:insideV w:val=\"single\" w:sz=\"4\" w:color=\"999999\"/></w:tblBorders></w:tblPr></w:style>\n  </w:styles>",
        style("ListParagraph", "List Paragraph", "Normal", ""),
        style("TableHeader", "Table Header", "Normal", "<w:rPr><w:b/></w:rPr>")
    );
    let files = vec![
        ("[Content_Types].xml".to_string(), "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n      <Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">\n        <Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/>\n        <Default Extension=\"xml\" ContentType=\"application/xml\"/>\n        <Override PartName=\"/word/document.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml\"/>\n        <Override PartName=\"/word/styles.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml\"/>\n        <Override PartName=\"/word/numbering.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.numbering+xml\"/>\n      </Types>".to_string()),
        ("_rels/.rels".to_string(), "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n      <Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\n        <Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"word/document.xml\"/>\n      </Relationships>".to_string()),
        ("word/_rels/document.xml.rels".to_string(), "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n      <Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\n        <Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles\" Target=\"styles.xml\"/>\n        <Relationship Id=\"rId2\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/numbering\" Target=\"numbering.xml\"/>\n      </Relationships>".to_string()),
        ("word/document.xml".to_string(), format!("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n      <w:document {W_NS}><w:body>{}<w:sectPr><w:pgSz w:w=\"11906\" w:h=\"16838\"/><w:pgMar w:top=\"1440\" w:right=\"1440\" w:bottom=\"1440\" w:left=\"1440\"/></w:sectPr></w:body></w:document>", body.join(""))),
        ("word/styles.xml".to_string(), format!("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>{styles}")),
        ("word/numbering.xml".to_string(), format!("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n      <w:numbering {W_NS}>\n        <w:abstractNum w:abstractNumId=\"0\">\n          {lvls}\n        </w:abstractNum>\n        <w:num w:numId=\"1\"><w:abstractNumId w:val=\"0\"/></w:num>\n      </w:numbering>")),
    ];
    zip_write(&files)
}

fn col_name(i: usize) -> String {
    let mut s = String::new();
    let mut i = i + 1;
    while i > 0 {
        s = format!(
            "{}{}",
            char::from_u32(65 + ((i - 1) % 26) as u32).unwrap(),
            s
        );
        i = (i - 1) / 26;
    }
    s
}

pub fn parse_tsv(text: &str) -> Vec<Vec<Value>> {
    sanitize(text)
        .split("\r\n")
        .flat_map(|s| s.split('\n'))
        .map(|line| {
            line.split('\t')
                .map(|c| {
                    let t = c.trim();
                    if !t.is_empty() {
                        if let Ok(n) = t.parse::<f64>() {
                            if n.is_finite() {
                                return serde_json::json!(n);
                            }
                        }
                    }
                    Value::String(c.to_string())
                })
                .collect()
        })
        .collect()
}

fn sheet_xml(rows: &[Vec<Value>]) -> String {
    let body: String = rows
        .iter()
        .enumerate()
        .map(|(r, cells)| {
            let cs: String = cells
                .iter()
                .enumerate()
                .map(|(c, v)| {
                    let ref_ = format!("{}{}", col_name(c), r + 1);
                    match v {
                        Value::Null => String::new(),
                        Value::String(s) if s.is_empty() => String::new(),
                        Value::Number(n) if n.as_f64().map(|f| f.is_finite()).unwrap_or(false) => format!("<c r=\"{ref_}\"><v>{}</v></c>", crate::office::num_lit(n)),
                        other => format!("<c r=\"{ref_}\" t=\"inlineStr\"><is><t xml:space=\"preserve\">{}</t></is></c>", esc(&other.as_str().map(|s| s.to_string()).unwrap_or_else(|| other.to_string()))),
                    }
                })
                .collect();
            format!("<row r=\"{}\">{cs}</row>", r + 1)
        })
        .collect();
    format!("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><worksheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\"><sheetData>{body}</sheetData></worksheet>")
}

fn num_lit(n: &serde_json::Number) -> String {
    if let Some(i) = n.as_i64() {
        i.to_string()
    } else if let Some(u) = n.as_u64() {
        u.to_string()
    } else {
        format!("{}", n.as_f64().unwrap())
    }
}

pub fn sheets_to_xlsx(sheets: &[(String, Vec<Vec<Value>>)]) -> Result<Vec<u8>, String> {
    if sheets.is_empty() {
        return Err("no sheets to write".into());
    }
    let mut used: std::collections::BTreeSet<String> = Default::default();
    let mut clean: Vec<(String, &Vec<Vec<Value>>)> = Vec::new();
    for (i, (name, rows)) in sheets.iter().enumerate() {
        let base = if name.is_empty() {
            format!("Sheet{}", i + 1)
        } else {
            name.clone()
        };
        let mut nm: String = sanitize(&base)
            .chars()
            .map(|c| if "\\/*?:[]".contains(c) { ' ' } else { c })
            .collect::<String>()
            .trim()
            .chars()
            .take(31)
            .collect();
        if nm.is_empty() {
            nm = format!("Sheet{}", i + 1);
        }
        while used.contains(&nm.to_lowercase()) {
            nm = format!("{}~{}", nm.chars().take(28).collect::<String>(), used.len())
                .chars()
                .take(31)
                .collect();
        }
        used.insert(nm.to_lowercase());
        clean.push((nm, rows));
    }
    let overrides: String = (0..clean.len()).map(|i| format!("<Override PartName=\"/xl/worksheets/sheet{}.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml\"/>", i + 1)).collect();
    let sheet_tags: String = clean
        .iter()
        .enumerate()
        .map(|(i, (n, _))| {
            format!(
                "<sheet name=\"{}\" sheetId=\"{}\" r:id=\"rId{}\"/>",
                esc(n),
                i + 1,
                i + 1
            )
        })
        .collect();
    let rel_tags: String = (0..clean.len()).map(|i| format!("<Relationship Id=\"rId{}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet\" Target=\"worksheets/sheet{}.xml\"/>", i + 1, i + 1)).collect();
    let mut files = vec![
        ("[Content_Types].xml".to_string(), format!("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n      <Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">\n        <Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/>\n        <Default Extension=\"xml\" ContentType=\"application/xml\"/>\n        <Override PartName=\"/xl/workbook.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml\"/>\n        {overrides}\n      </Types>")),
        ("_rels/.rels".to_string(), "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n      <Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\n        <Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"xl/workbook.xml\"/>\n      </Relationships>".to_string()),
        ("xl/workbook.xml".to_string(), format!("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n      <workbook xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\">\n        <sheets>{sheet_tags}</sheets>\n      </workbook>")),
        ("xl/_rels/workbook.xml.rels".to_string(), format!("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n      <Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\n        {rel_tags}\n      </Relationships>")),
    ];
    for (i, (_, rows)) in clean.iter().enumerate() {
        files.push((format!("xl/worksheets/sheet{}.xml", i + 1), sheet_xml(rows)));
    }
    Ok(zip_write(&files))
}

pub fn office_write_tool(cwd: &str, path: &str, content: &Value) -> Value {
    let p = std::path::Path::new(path);
    let file = if p.is_absolute() {
        path.to_string()
    } else {
        std::path::Path::new(cwd)
            .join(path)
            .to_string_lossy()
            .into_owned()
    };
    let ext = std::path::Path::new(&file)
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy().to_lowercase()))
        .unwrap_or_default();
    let buf = match ext.as_str() {
        ".docx" => {
            let text = match content {
                Value::String(s) => s.clone(),
                Value::Array(a) => a
                    .iter()
                    .filter_map(|s| s["rows"].as_str())
                    .collect::<Vec<_>>()
                    .join("\n"),
                _ => String::new(),
            };
            text_to_docx(&text)
        }
        ".xlsx" => {
            let sheets: Vec<(String, Vec<Vec<Value>>)> = match content {
                Value::Array(a) => {
                    if a.is_empty() {
                        return crate::tools::error(
                            "office_write failed: sheets array is empty".into(),
                        );
                    }
                    a.iter()
                        .map(|s| {
                            let rows = match &s["rows"] {
                                Value::String(t) => parse_tsv(t),
                                Value::Array(r) => r
                                    .iter()
                                    .map(|row| row.as_array().cloned().unwrap_or_default())
                                    .collect(),
                                _ => vec![],
                            };
                            (s["name"].as_str().unwrap_or("").to_string(), rows)
                        })
                        .collect()
                }
                Value::String(t) => {
                    let lines: Vec<&str> = t
                        .split("\r\n")
                        .flat_map(|s| s.split('\n'))
                        .filter(|l| !l.trim().is_empty())
                        .collect();
                    if lines.len() > 5 && !t.contains('\t') {
                        return crate::tools::error("office_write failed: xlsx content looks like plain prose, not tab-separated rows; pass one sheet per row of tab-separated cells (what office_read prints)".into());
                    }
                    vec![("Sheet1".to_string(), parse_tsv(t))]
                }
                _ => return crate::tools::error("office_write failed: bad content".into()),
            };
            match sheets_to_xlsx(&sheets) {
                Ok(b) => b,
                Err(e) => return crate::tools::error(format!("office_write failed: {e}")),
            }
        }
        _ => {
            return crate::tools::error(format!(
                "office_write writes .docx and .xlsx only, got \"{ext}\""
            ))
        }
    };
    if let Err(e) = std::fs::write(&file, &buf) {
        return crate::tools::error(format!(
            "office_write failed: {}",
            crate::tools::node_err(&e, "open", &file)
        ));
    }
    crate::tools::text(format!("wrote {} bytes → {file}", buf.len()))
}
