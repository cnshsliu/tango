//! Attention-first home view: decision queue, scoped live progress and hints.
//!
//! Pure rendering plus read-only focus bookkeeping. Every fact comes from the
//! worker-owned [`cache::Snapshot`]; this module never talks to the Runtime
//! and never mutates state. The host declares this file with
//! `#[path = "swarm_tui/attention/view.rs"] mod view;`, so `super::*` is the
//! `swarm_tui` host module (TuiData, `truncate`, `tab_bar`, serde helpers).

use super::*;

/// Facts older than this render as stale. Mirrors the cache's stale window.
const STALE_AFTER: Duration = Duration::from_secs(5);

/// Keyboard focus for the Attention queue, tracked by full key so reordering
/// never silently moves the selection and removal never silently retargets it.
#[derive(Debug, Default)]
pub(super) enum Focus {
    /// First paint: nothing pinned yet; the top priority row is adopted as
    /// soon as the queue has any row.
    #[default]
    First,
    /// Pinned to a full key; survives reordering until the key disappears.
    Key(attention::Key),
    /// The pinned key vanished from the queue. Enter and `h` stay blocked
    /// until the user moves deliberately.
    Removed,
}

impl Focus {
    /// Re-pin against a fresh snapshot: adopt the top row on first paint,
    /// keep a still-present key across reordering, and mark a vanished key
    /// as removed instead of retargeting it.
    pub(super) fn reconcile(&mut self, rows: &[attention::Row]) {
        match self {
            Focus::First => {
                if let Some(first) = rows.first() {
                    *self = Focus::Key(first.key.clone());
                }
            }
            Focus::Key(key) => {
                if !rows.iter().any(|r| &r.key == key) {
                    *self = Focus::Removed;
                }
            }
            Focus::Removed => {}
        }
    }

    /// Deliberate movement: clamp inside the queue; recovering from First or
    /// Removed lands on the edge the direction points at.
    pub(super) fn move_by(&mut self, rows: &[attention::Row], delta: isize) {
        if rows.is_empty() {
            *self = Focus::First;
            return;
        }
        let pos = match self {
            Focus::Key(key) => rows.iter().position(|r| &r.key == key),
            _ => None,
        };
        let next = match pos {
            Some(i) => (i as isize + delta).clamp(0, rows.len() as isize - 1) as usize,
            None => {
                if delta < 0 {
                    rows.len() - 1
                } else {
                    0
                }
            }
        };
        *self = Focus::Key(rows[next].key.clone());
    }

    /// The pinned key, if any. `None` is the host's signal to block Enter
    /// and `h` until the selection is deliberate again.
    pub(super) fn key(&self) -> Option<attention::Key> {
        match self {
            Focus::Key(key) => Some(key.clone()),
            _ => None,
        }
    }

    /// Row index to highlight: the pinned key, row 0 on first paint, or none
    /// after removal.
    fn focused_index(&self, rows: &[attention::Row]) -> Option<usize> {
        match self {
            Focus::Key(key) => rows.iter().position(|r| &r.key == key),
            Focus::First => (!rows.is_empty()).then_some(0),
            Focus::Removed => None,
        }
    }
}

fn kind_label(kind: attention::Kind) -> &'static str {
    match kind {
        attention::Kind::Approval => "Approval",
        attention::Kind::Pause => "Pause",
        attention::Kind::Stall => "Stall",
        attention::Kind::Acceptance => "Acceptance",
    }
}

/// Render the Attention home as exactly `height` lines of at most `width`
/// cells. Header and tabs sit above the queue; the compact live summary and
/// hints are reserved below it, so the queue scrolls in
/// `height.saturating_sub(4)` rows.
pub(super) fn render(data: &TuiData, width: usize, height: usize) -> Vec<String> {
    if height == 0 {
        return Vec::new();
    }
    let snapshot = data.attention.as_ref();
    let stale = snapshot.is_some_and(|s| s.updated.elapsed() > STALE_AFTER);

    let mut header = String::from("Needs your attention");
    if let Some(s) = snapshot {
        // The base title is a width guarantee (it must survive at 20
        // columns); the decision count is appended only when the full
        // header fits, since `truncate` would otherwise spend the last
        // cell on an ellipsis and clip the title itself.
        let full = format!("{header} · {} decision(s)", s.rows.len());
        if truncate(&full, width) == full {
            header = full;
        }
    }
    let mut lines = vec![
        truncate(&header, width),
        truncate(&tab_bar(data.view, width), width),
    ];
    let queue_rows = height.saturating_sub(4);
    // The summary and hints are pinned below the queue: pad a short or
    // empty queue so they keep their rows instead of floating up.
    let mut body = queue_lines(data, snapshot, stale, width, queue_rows);
    body.resize(queue_rows, String::new());
    lines.extend(body);
    lines.push(progress_line(data, snapshot, stale, width));
    lines.push(hint_line(data, stale, width));
    lines.truncate(height);
    lines.resize(height, String::new());
    lines
}

/// Compact live summary rendered below the queue. Active/paused project
/// counts come from `data.swarms`; task buckets, spend and coverage come
/// from the snapshot's [`attention::Progress`]. Zero task buckets are
/// omitted so freshness, spend and checked/eligible coverage stay visible
/// at 80 columns; at tiny widths the freshness warning wins over counts.
fn progress_line(
    data: &TuiData,
    snapshot: Option<&cache::Snapshot>,
    stale: bool,
    width: usize,
) -> String {
    if data.offline {
        return truncate("offline — last known state; recovery in progress", width);
    }
    if width < 24 {
        return truncate(
            if stale {
                "stale — re-reading"
            } else {
                "live"
            },
            width,
        );
    }
    let Some(s) = snapshot else {
        return truncate("connecting…", width);
    };
    let active = data
        .swarms
        .iter()
        .filter(|p| text(p, "state") == "running")
        .count();
    let paused = data
        .swarms
        .iter()
        .filter(|p| text(p, "state") == "paused")
        .count();
    let mut parts: Vec<String> = Vec::new();
    if active > 0 {
        parts.push(format!("{active} active"));
    }
    if paused > 0 {
        parts.push(format!("{paused} paused"));
    }
    // Task buckets from active projects only: 0 doing, 1 blocked, 2 done,
    // 3 everything else. Zero buckets stay off the compact line.
    for (label, n) in [
        ("doing", s.progress.tasks[0]),
        ("blocked", s.progress.tasks[1]),
        ("done", s.progress.tasks[2]),
        ("other", s.progress.tasks[3]),
    ] {
        if n > 0 {
            parts.push(format!("{n} {label}"));
        }
    }
    if parts.is_empty() {
        parts.push("no active projects".to_string());
    }
    let spend = match s.progress.spend_cny {
        Some(v) if v.is_finite() => format!("¥{v:.2}"),
        _ => "¥?".to_string(),
    };
    parts.push(spend);
    if stale {
        // Freshness means age beyond the stale window, not raw elapsed.
        parts.push(format!(
            "stale {}s",
            s.updated.elapsed().saturating_sub(STALE_AFTER).as_secs()
        ));
    }
    parts.push(format!("checked {}/{}", s.checked, s.eligible));
    if !s.progress.partial_projects.is_empty() {
        parts.push(format!("partial {}", s.progress.partial_projects.len()));
    }
    if !s.progress.unknown_spend.is_empty() {
        parts.push(format!("spend? {}", s.progress.unknown_spend.len()));
    }
    truncate(&parts.join(" · "), width)
}

/// Queue body. `No decisions needed` appears only on fresh, complete
/// coverage; anything less explicit says what is still being checked. A
/// removed selection always keeps its notice, even when the queue is empty,
/// and is never retargeted automatically.
fn queue_lines(
    data: &TuiData,
    snapshot: Option<&cache::Snapshot>,
    stale: bool,
    width: usize,
    rows: usize,
) -> Vec<String> {
    let mut out = Vec::new();
    if rows == 0 {
        return out;
    }
    let Some(s) = snapshot else {
        out.push(truncate("  Loading current decisions…", width));
        return out;
    };
    if matches!(data.focus, Focus::Removed) {
        out.push(truncate("  Item changed — select again (↑↓/jk)", width));
    }
    if s.rows.is_empty() {
        if data.offline {
            out.push(truncate("  Offline — showing last known state", width));
        } else if stale {
            out.push(truncate(
                &format!(
                    "  Stale — re-reading projects ({}s ago)",
                    s.updated.elapsed().as_secs()
                ),
                width,
            ));
        } else if !s.incomplete.is_empty() || !s.progress.partial_projects.is_empty() {
            let pending = s.incomplete.len().max(s.progress.partial_projects.len()).max(1);
            out.push(truncate(&format!("  Still checking {pending} project(s)…"), width));
        } else {
            out.push(truncate(
                &format!(
                    "  No decisions needed across {} project(s)",
                    data.swarms.len()
                ),
                width,
            ));
        }
        return out;
    }
    let focused = data.focus.focused_index(&s.rows);
    let selected = focused.unwrap_or(0);
    let first = (selected + 1).saturating_sub(rows);
    for (i, row) in s.rows.iter().enumerate().skip(first).take(rows) {
        let marker = if focused == Some(i) { "▶" } else { " " };
        let title = s.titles.get(&row.key).map(String::as_str).unwrap_or("");
        let project = if title.is_empty() {
            short(&row.key.0)
        } else {
            format!("{} · {}", short(&row.key.0), title)
        };
        let line = format!(
            "{marker} {:>2}. {} · {} · {} · {} · {}",
            i + 1,
            kind_label(row.key.1),
            row.action,
            row.reason,
            short(&row.key.2),
            project,
        );
        out.push(truncate(&line, width));
    }
    out
}

/// Hint bar. Kept short so a status notice appended at the end is still
/// visible at 80 columns.
fn hint_line(data: &TuiData, stale: bool, width: usize) -> String {
    let mut hint = if matches!(data.focus, Focus::Removed) {
        "↑↓/jk reselect · Enter/h blocked · Tab/1-4 · q quit".to_string()
    } else {
        "↑↓/jk move · Enter/h inspect · Tab/1-4 · r refresh · q quit".to_string()
    };
    // A status notice is the priority suffix and must survive at 80
    // columns; when one is present the freshness/offline decorations yield
    // (the pinned summary line already carries "stale Ns" / "offline").
    if !data.status.is_empty() {
        hint.push_str(&format!(" · {}", data.status));
    } else {
        if data.offline {
            hint.push_str(" · offline");
        } else if stale {
            hint.push_str(" · stale");
        }
    }
    truncate(&hint, width)
}

#[cfg(test)]
mod tests {
    use super::*;
    use unicode_width::UnicodeWidthStr;

    fn decision(kind: attention::Kind, swarm: &str, target: &str, reason: &str) -> attention::Row {
        let mut r = attention::row(kind, swarm, target, Some(5));
        r.reason = reason.to_string();
        r
    }

    fn snapshot(
        rows: Vec<attention::Row>,
        incomplete: Vec<String>,
        spend: Option<f64>,
    ) -> cache::Snapshot {
        let titles = rows
            .iter()
            .map(|r| (r.key.clone(), format!("goal-{}", r.key.0)))
            .collect();
        cache::Snapshot {
            rows,
            incomplete,
            checked: 1,
            eligible: 1,
            updated: Instant::now(),
            progress: attention::Progress {
                spend_cny: spend,
                tasks: [1, 0, 0, 0],
                partial_projects: Vec::new(),
                unknown_spend: Vec::new(),
            },
            titles,
        }
    }

    fn data_with(snapshot: Option<cache::Snapshot>) -> TuiData {
        TuiData {
            attention: snapshot,
            offline: false,
            focus: Focus::default(),
            view: 4,
            swarms: vec![
                json!({"swarmId": "swarm-a", "state": "running"}),
                json!({"swarmId": "swarm-b", "state": "paused"}),
            ],
            ..Default::default()
        }
    }

    #[test]
    fn attention_focus_first_paint_and_pinning() {
        let rows = vec![
            decision(attention::Kind::Approval, "s", "ap-1", "read"),
            decision(attention::Kind::Stall, "s", "t-1", "No progress"),
        ];
        let mut f = Focus::default();
        assert_eq!(f.key(), None);
        f.reconcile(&rows);
        assert_eq!(f.key(), Some(rows[0].key.clone()));
        // Reordering keeps the pinned key, not the position.
        let reordered = vec![rows[1].clone(), rows[0].clone()];
        f.reconcile(&reordered);
        assert_eq!(f.key(), Some(rows[0].key.clone()));
        assert_eq!(f.focused_index(&reordered), Some(1));
    }

    #[test]
    fn attention_focus_insertion_ahead_and_identical_titles() {
        let a = decision(attention::Kind::Approval, "s", "ap-a", "read");
        let b = decision(attention::Kind::Approval, "s", "ap-b", "read");
        let mut f = Focus::Key(b.key.clone());
        // A new higher-priority row appears ahead; the pin follows the key.
        let grown = vec![a.clone(), b.clone()];
        f.reconcile(&grown);
        assert_eq!(f.key(), Some(b.key.clone()));
        assert_eq!(f.focused_index(&grown), Some(1));
        // Identical titles and a shared short prefix must not confuse the
        // key-based pin.
        let same_title = |target: &str| {
            let mut r = decision(attention::Kind::Pause, "shared-s", target, "x");
            r.reason = "same".to_string();
            r
        };
        let x = same_title("t-x");
        let y = same_title("t-y");
        let mut f = Focus::Key(y.key.clone());
        f.reconcile(&[y.clone(), x.clone()]);
        assert_eq!(f.key(), Some(y.key.clone()));
        assert_eq!(f.focused_index(&[x, y]), Some(1));
    }

    #[test]
    fn attention_focus_removal_requires_movement() {
        let a = decision(attention::Kind::Approval, "s", "ap-a", "read");
        let b = decision(attention::Kind::Approval, "s", "ap-b", "read");
        let mut f = Focus::Key(a.key.clone());
        // The pinned key vanished: selection is removed, Enter/h stay blocked.
        f.reconcile(&[b.clone()]);
        assert_eq!(f.key(), None);
        assert_eq!(f.focused_index(&[b.clone()]), None);
        // Deliberate movement recovers onto the row the direction points at.
        f.move_by(&[b.clone()], 1);
        assert_eq!(f.key(), Some(b.key.clone()));
        let mut f = Focus::Key(a.key.clone());
        f.reconcile(&[b.clone()]);
        f.move_by(&[b.clone()], -1);
        assert_eq!(f.key(), Some(b.key.clone()));
        // Movement clamps at both edges.
        f.move_by(&[b.clone()], 5);
        assert_eq!(f.key(), Some(b.key.clone()));
        f.move_by(&[b.clone()], -99);
        assert_eq!(f.key(), Some(b.key.clone()));
        // An empty queue resets to first paint instead of a dangling key.
        f.move_by(&[], 1);
        assert_eq!(f.key(), None);
        assert!(matches!(f, Focus::First));
    }

    #[test]
    fn attention_view_render_heights_and_widths() {
        let rows: Vec<_> = (0..30)
            .map(|i| {
                // Multiline CJK titles with control characters in evidence.
                decision(
                    attention::Kind::Approval,
                    &format!("swarm-{i:02}"),
                    &format!("ap-{i}"),
                    &format!("read · scope-{i}\u{7f}"),
                )
            })
            .collect();
        let mut snap = snapshot(rows, Vec::new(), Some(0.0));
        for r in &snap.rows {
            snap.titles
                .insert(r.key.clone(), "多行目标\n第二行".to_string());
        }
        for w in 0..=100usize {
            for h in [0usize, 1, 4, 9, 12] {
                let mut d = data_with(Some(snap.clone()));
                d.focus = Focus::Key(snap.rows[29].key.clone());
                let lines = render(&d, w, h);
                assert_eq!(lines.len(), h, "w={w} h={h}");
                for line in &lines {
                    assert!(
                        UnicodeWidthStr::width(line.as_str()) <= w,
                        "w={w} h={h} line={line:?} width={}",
                        UnicodeWidthStr::width(line.as_str())
                    );
                }
                if w >= 20 && h >= 1 {
                    assert!(
                        lines[0].contains("Needs your attention"),
                        "w={w} h={h} {:?}",
                        lines[0]
                    );
                }
            }
        }
    }

    #[test]
    fn attention_view_scrolls_to_focused_row() {
        let rows: Vec<_> = (0..30)
            .map(|i| {
                decision(
                    attention::Kind::Approval,
                    &format!("swarm-{i:02}"),
                    &format!("ap-{i}"),
                    "read",
                )
            })
            .collect();
        let snap = snapshot(rows, Vec::new(), Some(0.0));
        let mut d = data_with(Some(snap.clone()));
        d.focus = Focus::Key(snap.rows[29].key.clone());
        let lines = render(&d, 80, 9);
        // Header, tabs, then the queue window; summary and hint come below.
        let body = lines[2..7].join("\n");
        assert!(body.contains("30."), "{body}");
        assert!(body.contains("ap-29"), "{body}");
        assert!(!body.contains("ap-00"), "{body}");
        assert_eq!(body.matches('▶').count(), 1, "{body}");
        assert!(lines[7].contains("checked 1/1"), "{:?}", lines[7]);
    }

    #[test]
    fn attention_view_loading_and_empty_states() {
        // Before the first snapshot the queue is still loading.
        let d = data_with(None);
        let lines = render(&d, 80, 9);
        assert_eq!(lines.len(), 9);
        assert!(lines.join("\n").contains("Loading"), "{:?}", lines);
        assert!(!lines.join("\n").contains("No decisions needed"));

        // Fresh, complete, empty coverage: the only state allowed to say so,
        // and it names how many projects were checked.
        let d = data_with(Some(snapshot(Vec::new(), Vec::new(), Some(0.0))));
        let rendered = render(&d, 80, 9).join("\n");
        assert!(
            rendered.contains("No decisions needed across 2 project(s)"),
            "{rendered}"
        );

        // A removed selection on a fresh empty queue still shows its notice
        // alongside the empty state, and nothing is auto-selected.
        let gone = decision(attention::Kind::Approval, "s", "ap-gone", "read");
        let mut d = data_with(Some(snapshot(Vec::new(), Vec::new(), Some(0.0))));
        d.focus = Focus::Key(gone.key.clone());
        d.focus.reconcile(&[]);
        assert!(matches!(d.focus, Focus::Removed));
        let rendered = render(&d, 80, 9).join("\n");
        assert!(rendered.contains("No decisions needed"), "{rendered}");
        assert!(rendered.contains("Item changed — select again"), "{rendered}");
        assert!(rendered.contains("Enter/h blocked"), "{rendered}");

        // Missing reads: still checking, never "No decisions needed".
        let d = data_with(Some(snapshot(
            Vec::new(),
            vec!["swarm-x: swarm.get missing".to_string()],
            Some(0.0),
        )));
        let rendered = render(&d, 80, 9).join("\n");
        assert!(rendered.contains("Still checking"), "{rendered}");
        assert!(!rendered.contains("No decisions needed"), "{rendered}");

        // Partial task reads count as incomplete coverage too.
        let mut snap = snapshot(Vec::new(), Vec::new(), Some(0.0));
        snap.progress.partial_projects = vec!["swarm-a".to_string()];
        let rendered = render(&data_with(Some(snap)), 80, 9).join("\n");
        assert!(rendered.contains("Still checking"), "{rendered}");
        assert!(!rendered.contains("No decisions needed"), "{rendered}");

        // Stale facts and offline both suppress the empty-state claim.
        let mut stale_snap = snapshot(Vec::new(), Vec::new(), Some(0.0));
        stale_snap.updated = Instant::now()
            .checked_sub(STALE_AFTER + Duration::from_secs(1))
            .unwrap();
        let d = data_with(Some(stale_snap));
        let rendered = render(&d, 80, 9).join("\n");
        assert!(rendered.contains("Stale"), "{rendered}");
        assert!(!rendered.contains("No decisions needed"), "{rendered}");
        let mut d = data_with(Some(snapshot(Vec::new(), Vec::new(), Some(0.0))));
        d.offline = true;
        let rendered = render(&d, 80, 9).join("\n");
        assert!(rendered.contains("offline"), "{rendered}");
        assert!(!rendered.contains("No decisions needed"), "{rendered}");
    }

    #[test]
    fn attention_view_progress_money_and_coverage() {
        let rows = vec![decision(
            attention::Kind::Approval,
            "swarm-a",
            "ap-1",
            "read",
        )];
        // Known ¥0.00 spend renders exactly; unknown spend renders ¥?.
        let d = data_with(Some(snapshot(rows.clone(), Vec::new(), Some(0.0))));
        let rendered = render(&d, 80, 9).join("\n");
        assert!(rendered.contains("¥0.00"), "{rendered}");
        assert!(rendered.contains("1 active · 1 paused"), "{rendered}");
        assert!(rendered.contains("1 doing"), "{rendered}");
        assert!(!rendered.contains("0 blocked"), "{rendered}");
        assert!(rendered.contains("checked 1/1"), "{rendered}");
        assert!(rendered.contains("Approval"), "{rendered}");
        assert!(rendered.contains("Review scope"), "{rendered}");
        assert!(rendered.contains("read"), "{rendered}");
        assert!(rendered.contains("goal-swarm-a"), "{rendered}");

        // Task buckets beyond doing render with their own labels.
        let mut snap = snapshot(rows.clone(), Vec::new(), Some(0.0));
        snap.progress.tasks = [1, 2, 3, 4];
        let rendered = render(&data_with(Some(snap)), 80, 9).join("\n");
        for expect in ["1 doing", "2 blocked", "3 done", "4 other"] {
            assert!(rendered.contains(expect), "{expect} not in {rendered}");
        }

        // Unknown spend and partial projects surface compactly.
        let mut snap = snapshot(rows, Vec::new(), None);
        snap.progress.unknown_spend = vec!["swarm-a".to_string()];
        snap.progress.partial_projects = vec!["swarm-a".to_string()];
        let d = data_with(Some(snap));
        let rendered = render(&d, 80, 9).join("\n");
        assert!(rendered.contains("¥?"), "{rendered}");
        assert!(rendered.contains("partial 1"), "{rendered}");
        assert!(rendered.contains("spend? 1"), "{rendered}");
    }

    #[test]
    fn attention_view_summary_and_status_visible_at_80() {
        // Stale facts keep their freshness marker visible at 80 columns,
        // and a status notice appended to the hint survives there too.
        let rows = vec![decision(
            attention::Kind::Approval,
            "swarm-a",
            "ap-1",
            "read",
        )];
        let mut stale_snap = snapshot(rows, Vec::new(), Some(12.5));
        stale_snap.updated = Instant::now()
            .checked_sub(STALE_AFTER + Duration::from_secs(3))
            .unwrap();
        let mut d = data_with(Some(stale_snap));
        d.status = "refresh queued".to_string();
        let lines = render(&d, 80, 9);
        for line in &lines {
            assert!(UnicodeWidthStr::width(line.as_str()) <= 80, "{line:?}");
        }
        let rendered = lines.join("\n");
        assert!(rendered.contains("stale 3s"), "{rendered}");
        assert!(rendered.contains("¥12.50"), "{rendered}");
        assert!(rendered.contains("checked 1/1"), "{rendered}");
        assert!(rendered.contains("refresh queued"), "{rendered}");
        assert!(lines[8].contains("q quit"), "{:?}", lines[8]);

        // The summary sits below the queue, not above it.
        let d = data_with(Some(snapshot(
            vec![decision(attention::Kind::Approval, "swarm-a", "ap-1", "read")],
            Vec::new(),
            Some(0.0),
        )));
        let lines = render(&d, 80, 9);
        assert!(lines[2].contains("Approval"), "{:?}", lines[2]);
        assert!(lines[7].contains("checked 1/1"), "{:?}", lines[7]);
        assert!(lines[8].contains("q quit"), "{:?}", lines[8]);
    }
}
