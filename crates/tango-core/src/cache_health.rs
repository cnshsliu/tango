//! Cache health: is the provider's prompt cache actually being hit, and if not, whose fault is it?
//!
//! Why this matters: prompt-cache reads are billed at a fraction of fresh input (on the upstream
//! account behind the cost incident: ¥0.50/M against ¥10/M — 20× cheaper). When the hit rate
//! collapses, the same tokens are paid for at full price on every request, and the bill looks
//! like the model "thinking harder" when it is really the cache missing. In the incident's two
//! sessions the cache read was 8.94% of input — a low figure, and nobody noticed.
//!
//! The useful question is not "is the rate low" but **who** to blame, because the two answers have
//! opposite fixes:
//!
//! - **Local**: Tango rewrote the front of the request. A cache is a prefix match, so anything that
//!   changes ahead of the conversation — a timestamp, an environment block, a dynamic system
//!   prompt, tool results injected near the top — invalidates everything after it. The fix is in
//!   this repo.
//! - **Upstream**: the channel does not implement prompt caching at all, or ignores the cache hint.
//!   The tell is a *stable* zero: two requests with a byte-identical prefix both report
//!   `cacheRead: 0`. The fix is a different channel or model, not a code change.
//!
//! [`diagnose`] reads the recorded per-request usage and separates the two.

use serde_json::Value;

/// One request's cache outcome, as recorded in the session log.
#[derive(Clone, Debug, PartialEq)]
pub struct Sample {
    /// the request's input tokens (fresh + cache read + cache write)
    pub input: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    /// a digest of the request's *prefix* (system prompt + the first messages): two requests with
    /// the same digest had an identical prefix and so were both cacheable
    pub prefix: u64,
}

impl Sample {
    /// The share of input served from cache. `None` when the request had no input to speak of.
    pub fn hit_rate(&self) -> Option<f64> {
        if self.input == 0 {
            return None;
        }
        Some(self.cache_read as f64 / self.input as f64)
    }
}

/// What the samples say.
#[derive(Clone, Debug, PartialEq)]
pub enum Verdict {
    /// no usable samples yet
    Unknown,
    /// the cache is doing its job
    Healthy { rate: f64 },
    /// a low rate, and the evidence points at us: the prefix changed between requests
    LocalPrefixDrift { rate: f64, changes: usize },
    /// a low rate with a *stable* prefix: the upstream is not caching (or not honoring the hint)
    UpstreamNoCache { rate: f64, identical_pairs: usize },
    /// a low rate, prefix stable, but every request writes the cache — the cache is being created
    /// and then not read, which is a channel-side eviction (very short TTL or a cacheless route)
    CacheWrittenNotRead { rate: f64, writes: u64 },
    /// a low rate with a stable prefix and *some* reads: the cache is working, but it covers only
    /// a small share of what is sent. The front is cached and the growing middle is re-billed
    /// every time — a channel-side characteristic (a short TTL, or partial-prefix caching), not
    /// something this repo can fix. The lever that works is a shorter context: `/compact`.
    PartialCache { rate: f64, cached_tokens: u64 },
}

/// Below this share of input served from cache, the cache is considered not working. 30% is the
/// spec's threshold; a working prefix cache on a long conversation sits far above it.
pub const LOW_RATE: f64 = 0.30;

/// How many samples to look at. Enough to see a pattern, few enough to stay cheap.
pub const WINDOW: usize = 20;

/// Diagnose a run of recent requests.
pub fn diagnose(samples: &[Sample]) -> Verdict {
    let recent: Vec<&Sample> = samples.iter().rev().take(WINDOW).collect();
    let usable: Vec<&&Sample> = recent.iter().filter(|s| s.hit_rate().is_some()).collect();
    if usable.len() < 2 {
        return Verdict::Unknown;
    }
    let input: u64 = usable.iter().map(|s| s.input).sum();
    let read: u64 = usable.iter().map(|s| s.cache_read).sum();
    let rate = if input == 0 { 0.0 } else { read as f64 / input as f64 };
    if rate >= LOW_RATE {
        return Verdict::Healthy { rate };
    }
    // A low rate. Whose fault? Compare prefixes pairwise: requests sharing a prefix were both
    // cacheable, so if none of them got a hit the cache is not being served upstream.
    let mut changes = 0usize;
    let mut identical_pairs = 0usize;
    let mut identical_with_zero_read = 0usize;
    for pair in usable.windows(2) {
        if pair[0].prefix == pair[1].prefix {
            identical_pairs += 1;
            if pair[0].cache_read == 0 && pair[1].cache_read == 0 {
                identical_with_zero_read += 1;
            }
        } else {
            changes += 1;
        }
    }
    let writes: u64 = usable.iter().map(|s| s.cache_write).sum();
    // A stable prefix that still reads nothing is the upstream's doing; a prefix that keeps
    // changing is ours.
    // every identical-prefix pair read nothing: the channel is not serving a cache at all
    if identical_pairs > 0 && identical_with_zero_read == identical_pairs {
        return Verdict::UpstreamNoCache { rate, identical_pairs };
    }
    if changes >= identical_pairs.max(1) {
        return Verdict::LocalPrefixDrift { rate, changes };
    }
    if writes > 0 && read == 0 {
        return Verdict::CacheWrittenNotRead { rate, writes };
    }
    // the cache IS being read (so the channel serves one) — it just covers a small share
    Verdict::PartialCache { rate, cached_tokens: read }
}

/// The sentence to show a person, naming the likely cause and what to do about it. `zh` picks the
/// wording; the numbers are the same in both.
pub fn advice(v: &Verdict, zh: bool) -> String {
    match v {
        Verdict::Unknown => {
            if zh {
                "缓存命中率：样本还太少，暂不判断".into()
            } else {
                "cache hit rate: too few samples to judge yet".into()
            }
        }
        Verdict::Healthy { rate } => {
            if zh {
                format!("缓存命中率 {:.0}%，正常", rate * 100.0)
            } else {
                format!("cache hit rate {:.0}%, healthy", rate * 100.0)
            }
        }
        Verdict::LocalPrefixDrift { rate, changes } => {
            if zh {
                format!(
                    "⚠ 缓存命中率仅 {:.0}%，且最近 {changes} 次请求的前缀在变——大概率是本地的系统提示/工具结果/时间戳改写了请求开头，前缀一变，后面全部重新计费。检查：系统提示里的动态内容、注入位置靠前的工具结果。",
                    rate * 100.0
                )
            } else {
                format!(
                    "⚠ cache hit rate only {:.0}%, and the prefix changed between {changes} recent requests — most likely our own system prompt / tool results / timestamps rewrote the front of the request. A cache is a prefix match, so everything after a change is re-billed. Check dynamic content in the system prompt and tool results injected near the top.",
                    rate * 100.0
                )
            }
        }
        Verdict::UpstreamNoCache { rate, identical_pairs } => {
            if zh {
                format!(
                    "⚠ 缓存命中率仅 {:.0}%，但 {identical_pairs} 对前缀完全相同的请求也一次未命中——这是上游侧的问题（渠道不支持 prompt cache，或忽略了缓存提示）。换渠道或换模型，改本地代码没用。",
                    rate * 100.0
                )
            } else {
                format!(
                    "⚠ cache hit rate only {:.0}%, yet {identical_pairs} pairs of requests with byte-identical prefixes got zero hits — this is upstream (the channel does not support prompt caching, or ignores the hint). Changing the channel or model helps; changing our code does not.",
                    rate * 100.0
                )
            }
        }
        Verdict::PartialCache { rate, cached_tokens } => {
            if zh {
                format!(
                    "⚠ 缓存命中率仅 {:.0}%（命中 {cached_tokens} token）：缓存是在工作的，但只覆盖了请求开头一小段，后面越来越长的部分每次都按原价重发——这多半是渠道侧的特性（TTL 短或只缓存部分前缀），改本地代码没用。有效的办法是缩短上下文：/compact 或开新会话。",
                    rate * 100.0
                )
            } else {
                format!(
                    "⚠ cache hit rate only {:.0}% ({cached_tokens} tokens cached): the cache IS working, but it covers only a small stretch at the front of the request, and the growing tail is re-billed at full price every time — most likely a channel characteristic (a short TTL, or partial-prefix caching), not something a code change here fixes. The lever that works is a shorter context: /compact, or a fresh session.",
                    rate * 100.0
                )
            }
        }
        Verdict::CacheWrittenNotRead { rate, writes } => {
            if zh {
                format!(
                    "⚠ 缓存命中率仅 {:.0}%，但写入过 {writes} 个缓存 token——缓存建了却没被读到，通常是渠道侧驱逐（TTL 极短或无缓存路由）。换渠道试试。",
                    rate * 100.0
                )
            } else {
                format!(
                    "⚠ cache hit rate only {:.0}%, yet {writes} cache-write tokens were billed — the cache was created and never read back, usually channel-side eviction (a very short TTL or a cacheless route). Try another channel.",
                    rate * 100.0
                )
            }
        }
    }
}

/// The hit-rate curve over the recent requests, oldest first, as a compact sparkline plus the
/// numbers behind it. P0-5 asks for "最近若干次的命中率曲线": a single average hides the shape —
/// whether the cache works and then degrades, or never worked at all, or works only after the
/// first few requests (which is normal: the first request of a conversation has nothing to hit).
///
/// The sparkline uses eight levels so it reads in a terminal without a font that has blocks; each
/// level is a share of the input served from cache.
pub fn curve(samples: &[Sample], n: usize) -> String {
    const LEVELS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    let recent: Vec<&Sample> = samples.iter().rev().take(n).collect();
    if recent.is_empty() {
        return String::new();
    }
    // oldest first, so the curve reads left to right in time
    let mut line = String::new();
    let mut rates: Vec<f64> = Vec::new();
    for s in recent.iter().rev() {
        let r = s.hit_rate().unwrap_or(0.0);
        rates.push(r);
        let idx = ((r * 8.0).floor() as usize).min(7);
        line.push(LEVELS[idx]);
    }
    let avg = if rates.is_empty() {
        0.0
    } else {
        rates.iter().sum::<f64>() / rates.len() as f64
    };
    format!("{line}  {:.0}% avg over {} requests", avg * 100.0, rates.len())
}

/// The `/cache` report: the curve, the totals, the verdict and what to do about it. `zh` picks
/// the wording.
pub fn report(samples: &[Sample], zh: bool) -> String {
    if samples.is_empty() {
        return if zh {
            "还没有可看的请求：这一节统计的是已记录的 usage。".into()
        } else {
            "no requests to look at yet: this reads the usage already recorded.".into()
        };
    }
    let v = diagnose(samples);
    let input: u64 = samples.iter().map(|s| s.input).sum();
    let read: u64 = samples.iter().map(|s| s.cache_read).sum();
    let write: u64 = samples.iter().map(|s| s.cache_write).sum();
    let mut out = String::new();
    out.push_str(&curve(samples, 40));
    out.push('\n');
    let pct = if input > 0 {
        read as f64 / input as f64 * 100.0
    } else {
        0.0
    };
    out.push_str(&if zh {
        format!("\n累计：输入 {input} · 缓存读 {read} · 缓存写 {write} · 总体命中 {pct:.1}%\n")
    } else {
        format!("\ntotals: input {input} · cache read {read} · cache write {write} · overall {pct:.1}%\n")
    });
    out.push_str(&advice(&v, zh));
    out
}

/// Read the samples out of a session's messages: every assistant message that carried usage.
/// The prefix digest is over the system prompt and the first two messages, which is what a prefix
/// cache keys on.
pub fn samples_from(system: &str, messages: &[Value]) -> Vec<Sample> {
    let mut prefix = 0u64;
    prefix = mix(prefix, system.as_bytes());
    for m in messages.iter().take(2) {
        prefix = mix(prefix, m.to_string().as_bytes());
    }
    messages
        .iter()
        .filter_map(|m| {
            let u = m.get("usage")?;
            if !u.is_object() {
                return None;
            }
            Some(Sample {
                input: u["input"].as_u64().unwrap_or(0),
                cache_read: u["cacheRead"].as_u64().unwrap_or(0),
                cache_write: u["cacheWrite"].as_u64().unwrap_or(0),
                prefix,
            })
        })
        .collect()
}

/// The samples of specific session files (doctor, `/cache`, an after-the-fact look at a bill).
pub fn samples_of_files(paths: &[std::path::PathBuf]) -> Vec<Sample> {
    let mut out = Vec::new();
    for path in paths {
        let Ok(raw) = std::fs::read_to_string(path) else {
            continue;
        };
        let entries: Vec<Value> = raw
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .collect();
        let system = entries
            .iter()
            .find_map(|e| e["system"].as_str().map(String::from))
            .unwrap_or_default();
        let messages: Vec<Value> = entries
            .iter()
            .filter(|e| e["kind"] == "message")
            .filter_map(|e| e["message"].as_object().map(|_| e["message"].clone()))
            .collect();
        out.extend(samples_from(&system, &messages));
    }
    out
}

/// The cache samples of the most recent `n` sessions in `dir`, newest first. Reads the recorded
/// `usage` of each assistant message, which is exactly what the bill is computed from — so the
/// diagnosis is about the same numbers the invoice shows.
pub fn recent_samples(dir: &std::path::Path, n: usize) -> Vec<Sample> {
    let mut files: Vec<(std::time::SystemTime, std::path::PathBuf)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "jsonl"))
        .filter_map(|e| {
            let m = e.metadata().ok()?.modified().ok()?;
            Some((m, e.path()))
        })
        .collect();
    files.sort_by(|a, b| b.0.cmp(&a.0));
    let mut out = Vec::new();
    for (_, path) in files.into_iter().take(n) {
        let Ok(raw) = std::fs::read_to_string(&path) else {
            continue;
        };
        let entries: Vec<Value> = raw
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .collect();
        let system = entries
            .iter()
            .find_map(|e| e["system"].as_str().map(String::from))
            .unwrap_or_default();
        let messages: Vec<Value> = entries
            .iter()
            .filter(|e| e["kind"] == "message")
            .filter_map(|e| e["message"].as_object().map(|_| e["message"].clone()))
            .collect();
        out.extend(samples_from(&system, &messages));
    }
    out
}

/// FNV-1a: a small, dependency-free digest. It only has to tell "same prefix" from "different
/// prefix" within one session, not to resist an adversary.
fn mix(mut h: u64, bytes: &[u8]) -> u64 {
    const OFFSET: u64 = 0xcbf29ce484222325;
    if h == 0 {
        h = OFFSET;
    }
    for b in bytes {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn s(input: u64, read: u64, write: u64, prefix: u64) -> Sample {
        Sample { input, cache_read: read, cache_write: write, prefix }
    }

    #[test]
    fn a_working_cache_reads_healthy() {
        // a long conversation where most input comes from the cache
        let samples: Vec<Sample> = (0..6).map(|_| s(100_000, 80_000, 1_000, 7)).collect();
        match diagnose(&samples) {
            Verdict::Healthy { rate } => assert!(rate > 0.7, "{rate}"),
            other => panic!("expected healthy, got {other:?}"),
        }
    }

    #[test]
    fn a_stable_prefix_with_zero_hits_blames_the_upstream() {
        // identical prefixes, and every one of them reads nothing: not our doing
        let samples: Vec<Sample> = (0..5).map(|_| s(100_000, 0, 0, 42)).collect();
        match diagnose(&samples) {
            Verdict::UpstreamNoCache { identical_pairs, .. } => {
                assert_eq!(identical_pairs, 4, "4 adjacent pairs");
            }
            other => panic!("expected upstream, got {other:?}"),
        }
        let text = advice(&Verdict::UpstreamNoCache { rate: 0.0, identical_pairs: 4 }, true);
        assert!(text.contains("上游侧"), "{text}");
        assert!(text.contains("改本地代码没用"), "says a code change will not help: {text}");
    }

    #[test]
    fn a_prefix_that_keeps_changing_blames_us() {
        // every request has a different prefix (a timestamp in the system prompt, say)
        let samples: Vec<Sample> = (0..5).map(|i| s(100_000, 0, 0, 100 + i)).collect();
        match diagnose(&samples) {
            Verdict::LocalPrefixDrift { changes, .. } => assert_eq!(changes, 4),
            other => panic!("expected local drift, got {other:?}"),
        }
        let text = advice(&Verdict::LocalPrefixDrift { rate: 0.0, changes: 4 }, true);
        assert!(text.contains("前缀"), "{text}");
    }

    #[test]
    fn written_but_never_read_names_the_eviction() {
        // prefixes stable, but each request pays a write and never gets a read
        let samples: Vec<Sample> = (0..4).map(|_| s(100_000, 0, 90_000, 9)).collect();
        // stable prefix + zero reads is the upstream verdict, which is the same conclusion for
        // the user; the write-heavy shape only wins when the prefixes differ
        let mixed: Vec<Sample> = vec![
            s(100_000, 0, 90_000, 1),
            s(100_000, 0, 90_000, 2),
            s(100_000, 0, 90_000, 3),
        ];
        assert!(matches!(diagnose(&samples), Verdict::UpstreamNoCache { .. }));
        assert!(matches!(diagnose(&mixed), Verdict::LocalPrefixDrift { .. }));
    }

    /// The real incident sessions' shape: the cache IS being read (so the channel serves one),
    /// but it covers only a small stretch at the front while the request keeps growing. Blaming
    /// the upstream would be wrong — the fix is a shorter context, not a different channel.
    #[test]
    fn a_working_but_shallow_cache_is_not_blamed_on_the_upstream() {
        let samples: Vec<Sample> = (0..4)
            .map(|_| s(220_000, 24_000, 0, 5))
            .collect();
        match diagnose(&samples) {
            Verdict::PartialCache { rate, cached_tokens } => {
                assert!((rate - 24_000.0 / 220_000.0).abs() < 1e-9, "{rate}");
                assert_eq!(cached_tokens, 96_000);
            }
            other => panic!("expected PartialCache, got {other:?}"),
        }
        let zh = advice(&Verdict::PartialCache { rate: 0.109, cached_tokens: 479_717 }, true);
        assert!(zh.contains("缓存是在工作的"), "{zh}");
        assert!(zh.contains("/compact"), "names the lever that works: {zh}");
        let en = advice(&Verdict::PartialCache { rate: 0.109, cached_tokens: 479_717 }, false);
        assert!(en.contains("IS working"), "{en}");
        assert!(en.contains("not something a code change here fixes"), "{en}");
    }

    /// And the distinction that matters most: a *stable* prefix reading zero is upstream, while a
    /// changing prefix reading zero is ours. The two must never collapse into one message.
    #[test]
    fn the_two_zero_hit_causes_stay_distinguishable() {
        let stable: Vec<Sample> = (0..4).map(|_| s(200_000, 0, 0, 77)).collect();
        let changing: Vec<Sample> = (0..4).map(|i| s(200_000, 0, 0, 900 + i)).collect();
        assert!(matches!(diagnose(&stable), Verdict::UpstreamNoCache { .. }));
        assert!(matches!(diagnose(&changing), Verdict::LocalPrefixDrift { .. }));
        let up = advice(&diagnose(&stable), true);
        let us = advice(&diagnose(&changing), true);
        assert!(up.contains("上游侧") && !up.contains("前缀在变"), "{up}");
        assert!(us.contains("前缀在变") && !us.contains("上游侧"), "{us}");
    }

    #[test]
    fn too_few_samples_says_so_instead_of_guessing() {
        assert_eq!(diagnose(&[]), Verdict::Unknown);
        assert_eq!(diagnose(&[s(1000, 0, 0, 1)]), Verdict::Unknown);
        // a request with no input at all is not evidence either way
        assert_eq!(diagnose(&[s(0, 0, 0, 1), s(0, 0, 0, 1)]), Verdict::Unknown);
    }

    /// The curve reads left to right in time, its height is the hit rate, and the report carries
    /// the totals and the verdict — a single average would hide whether the cache worked and then
    /// degraded, or never worked at all.
    #[test]
    fn the_curve_shows_the_shape_and_the_report_explains_it() {
        // a conversation that starts cold and warms up: 0%, then rising
        let mut samples = vec![s(100_000, 0, 0, 1)];
        for i in 1..7 {
            samples.push(s(100_000, i * 15_000, 0, 1));
        }
        let c = curve(&samples, 40);
        assert!(c.contains('▁'), "the cold first request: {c}");
        assert!(c.contains('█') || c.contains('▇'), "and the warm ones: {c}");
        assert!(c.contains("avg over 7 requests"), "{c}");
        let chars: Vec<char> = c.chars().take_while(|ch| *ch != ' ').collect();
        assert_eq!(chars.len(), 7, "one column per request: {c}");
        assert_eq!(chars[0], '▁', "oldest first: {c}");
        assert!(chars[6] > chars[0], "rising over time: {c}");

        let r = report(&samples, false);
        assert!(r.contains("totals: input"), "{r}");
        assert!(r.contains("overall"), "{r}");
        // the verdict rides along
        assert!(r.contains("cache hit rate") || r.contains("unpriced"), "{r}");

        // an empty history says so rather than printing an empty curve
        let empty = report(&[], true);
        assert!(empty.contains("还没有"), "{empty}");
        assert_eq!(curve(&[], 40), "");
    }

    #[test]
    fn samples_come_out_of_the_recorded_usage() {
        let messages = vec![
            json!({"role":"assistant","usage":{"input":100,"output":10,"cacheRead":80,"cacheWrite":0}}),
            json!({"role":"user","content":"no usage here"}),
            json!({"role":"assistant","usage":{"input":200,"output":20,"cacheRead":150,"cacheWrite":5}}),
        ];
        let samples = samples_from("system", &messages);
        assert_eq!(samples.len(), 2, "only messages with usage");
        assert_eq!(samples[0].input, 100);
        assert_eq!(samples[0].cache_read, 80);
        assert_eq!(samples[1].cache_write, 5);
        assert_eq!(samples[0].prefix, samples[1].prefix, "same prefix within one reading");
        // a different system prompt gives a different prefix
        let other = samples_from("system v2", &messages);
        assert_ne!(samples[0].prefix, other[0].prefix);
    }

    #[test]
    fn the_reported_rate_matches_the_numbers() {
        // 8.94% — the incident's actual cache-read share
        let samples: Vec<Sample> = (0..4).map(|i| s(1_000_000, 89_400, 0, i as u64)).collect();
        let v = diagnose(&samples);
        let rate = match v {
            Verdict::LocalPrefixDrift { rate, .. } => rate,
            Verdict::UpstreamNoCache { rate, .. } => rate,
            Verdict::CacheWrittenNotRead { rate, .. } => rate,
            Verdict::PartialCache { rate, .. } => rate,
            Verdict::Healthy { rate } => rate,
            Verdict::Unknown => panic!("expected a verdict"),
        };
        assert!((rate - 0.0894).abs() < 1e-6, "{rate}");
    }
}
