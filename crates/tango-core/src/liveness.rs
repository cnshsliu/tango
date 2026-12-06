//! Who is really behind a recorded pid: a pid alone is not an identity (the kernel recycles
//! numbers). The record carries when it was written; a process that started afterwards is not
//! that process. Mirrors src/core/liveness.ts.
use std::collections::BTreeMap;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

/// Does pid exist right now? Signal 0 only probes; EPERM means it exists but is someone else's.
pub fn pid_alive(pid: u32) -> bool {
    if pid <= 1 {
        return false;
    }
    #[cfg(unix)]
    {
        let r = unsafe { libc::kill(pid as i32, 0) };
        if r == 0 {
            return true;
        }
        std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
    #[cfg(not(unix))]
    {
        Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH"])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).contains(&pid.to_string()))
            .unwrap_or(false)
    }
}

/// `ps -o etime=` → seconds: `05`, `1:03`, `21-04:51:59`, `0:00.13`. None when not one of those.
pub fn parse_etime(s: &str) -> Option<f64> {
    let mut t = s.trim();
    let mut days = 0f64;
    if let Some((d, rest)) = t.split_once('-') {
        days = d.parse().ok()?;
        t = rest;
    }
    let parts: Vec<&str> = t.split(':').collect();
    if parts.is_empty() {
        return None;
    }
    let mut sec = 0f64;
    for p in parts {
        sec = sec * 60.0 + p.parse::<f64>().ok()?;
    }
    Some(days * 86400.0 + sec)
}

/// The command line of pid as the OS reports it; empty when there is no such process.
pub fn process_command_line(pid: u32) -> Vec<String> {
    #[cfg(unix)]
    let out = Command::new("ps")
        .args(["-o", "command=", "-p", &pid.to_string()])
        .output();
    #[cfg(not(unix))]
    let out = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            &format!("(Get-CimInstance Win32_Process -Filter \"ProcessId={pid}\").CommandLine"),
        ])
        .output();
    match out {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout)
            .split('\n')
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect(),
        _ => Vec::new(),
    }
}

fn now_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as f64)
        .unwrap_or(0.0)
}

/// Estimated start (ms epoch) per pid, from `ps -o pid=,etime=`; one bad entry falls back to
/// asking one by one. Windows asks CIM creation dates instead.
pub fn process_starts(pids: &[u32]) -> BTreeMap<u32, f64> {
    let mut out = BTreeMap::new();
    let want: Vec<u32> = pids.iter().copied().filter(|p| pid_alive(*p)).collect();
    if want.is_empty() {
        return out;
    }
    #[cfg(unix)]
    {
        fn ask(list: &[u32], out: &mut BTreeMap<u32, f64>) {
            let ids = list
                .iter()
                .map(|p| p.to_string())
                .collect::<Vec<_>>()
                .join(",");
            let Ok(r) = Command::new("ps")
                .args(["-o", "pid=,etime=", "-p", &ids])
                .output()
            else {
                return;
            };
            if !r.status.success() && list.len() > 1 {
                return;
            }
            let now = now_ms();
            let re = regex::Regex::new(r"^\s*(\d+)\s+(\S+)\s*$").unwrap();
            for line in String::from_utf8_lossy(&r.stdout).split('\n') {
                if let Some(m) = re.captures(line) {
                    if let Some(sec) = parse_etime(m.get(2).unwrap().as_str()) {
                        out.insert(
                            m.get(1).unwrap().as_str().parse().unwrap(),
                            now - sec * 1000.0,
                        );
                    }
                }
            }
        };
        ask(&want, &mut out);
        let missing: Vec<u32> = want
            .iter()
            .copied()
            .filter(|p| !out.contains_key(p))
            .collect();
        for p in missing {
            ask(&[p], &mut out);
        }
    }
    #[cfg(not(unix))]
    {
        let filter = want
            .iter()
            .map(|p| format!("ProcessId={p}"))
            .collect::<Vec<_>>()
            .join(" or ");
        if let Ok(r) = Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", &format!("Get-CimInstance Win32_Process -Filter \"{filter}\" | ForEach-Object {{ \"$($_.ProcessId) $($_.CreationDate.ToUniversalTime().ToString('o'))\" }}")])
            .output()
        {
            let re = regex::Regex::new(r"^\s*(\d+)\s+(\S+)\s*$").unwrap();
            for line in String::from_utf8_lossy(&r.stdout).split('\n') {
                if let Some(m) = re.captures(line) {
                    if let Ok(ms) = chrono_like_parse(m.get(2).unwrap().as_str()) {
                        out.insert(m.get(1).unwrap().as_str().parse().unwrap(), ms);
                    }
                }
            }
        }
    }
    out
}

#[cfg(not(unix))]
fn chrono_like_parse(s: &str) -> Result<f64, ()> {
    // ISO 8601 from CIM; parse without a chrono dependency: YYYY-MM-DDTHH:MM:SS.mmmZ
    let b = s.as_bytes();
    if b.len() < 19 {
        return Err(());
    }
    let num = |r: std::ops::Range<usize>| -> Result<f64, ()> {
        s.get(r).and_then(|x| x.parse().ok()).ok_or(())
    };
    let (y, mo, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (h, mi, sec) = (num(11..13)?, num(14..16)?, num(17..19)?);
    let days = days_from_civil(y as i64, mo as i64, d as i64);
    Ok(((days * 86400 + h as i64 * 3600 + mi as i64 * 60 + sec as i64) as f64) * 1000.0)
}

#[cfg(unix)]
#[cfg(not(unix))]
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// ps reports whole seconds, so an estimated start can land up to a second late.
const START_SLACK_MS: f64 = 2_000.0;

/// Is pid still the process that wrote a record at `at` (ISO ts)? False when gone or started
/// after the record; when the age cannot be read, the plain "pid alive" answer stays.
pub fn is_same_process(pid: u32, at: Option<&str>, started_ms: Option<f64>) -> bool {
    if !pid_alive(pid) {
        return false;
    }
    let written = at.and_then(parse_iso_ms);
    match (written, started_ms) {
        (Some(w), Some(s)) => s <= w + START_SLACK_MS,
        _ => true,
    }
}

/// ISO-8601 (YYYY-MM-DDTHH:MM:SS[.mmm]Z) → ms epoch, without a chrono dependency.
pub fn parse_iso_ms(s: &str) -> Option<f64> {
    let b = s.as_bytes();
    if b.len() < 19 {
        return None;
    }
    let num = |r: std::ops::Range<usize>| -> Option<f64> { s.get(r)?.parse().ok() };
    let (y, mo, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (h, mi, sec) = (num(11..13)?, num(14..16)?, num(17..19)?);
    let frac = if b.len() > 20 && b[19] == b'.' {
        s.get(20..23)?.parse::<f64>().ok()?
    } else {
        0.0
    };
    let days = days_from_civil(y as i64, mo as i64, d as i64);
    Some(((days * 86400 + h as i64 * 3600 + mi as i64 * 60 + sec as i64) as f64) * 1000.0 + frac)
}

#[cfg(unix)]
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// is_same_process for one pid, reading its start time here.
pub fn still_holds(pid: u32, at: Option<&str>) -> bool {
    is_same_process(pid, at, process_starts(&[pid]).get(&pid).copied())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn etime_shapes() {
        assert_eq!(parse_etime("05"), Some(5.0));
        assert_eq!(parse_etime("1:03"), Some(63.0));
        assert_eq!(
            parse_etime("21-04:51:59"),
            Some(21.0 * 86400.0 + 4.0 * 3600.0 + 51.0 * 60.0 + 59.0)
        );
        assert_eq!(parse_etime("0:00.13"), Some(0.13));
        assert_eq!(parse_etime("nonsense"), None);
    }
    #[test]
    fn iso_parse_matches_known_epoch() {
        assert_eq!(parse_iso_ms("1970-01-01T00:00:00.000Z"), Some(0.0));
        assert_eq!(parse_iso_ms("2026-12-04T00:00:00Z"), Some(1796342400000.0));
    }
    #[test]
    fn self_pid_is_alive_and_holds_now() {
        let me = std::process::id();
        assert!(pid_alive(me));
        assert!(!pid_alive(0));
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis();
        let at = format_iso(now as f64);
        assert!(still_holds(me, Some(&at)));
        // a record written before this process started cannot be ours
        assert!(!is_same_process(
            me,
            Some("1970-01-01T00:00:00Z"),
            process_starts(&[me]).get(&me).copied()
        ));
    }
    fn format_iso(ms: f64) -> String {
        let secs = (ms / 1000.0) as i64;
        let days = secs.div_euclid(86400);
        let rem = secs.rem_euclid(86400);
        let (y, m, d) = civil_from_days(days);
        format!(
            "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
            rem / 3600,
            (rem % 3600) / 60,
            rem % 60
        )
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
}

/// Public wrapper for HTTP-date parsing (modelutil).
pub fn days_from_civil_pub(y: i64, m: i64, d: i64) -> i64 {
    days_from_civil(y, m, d)
}
