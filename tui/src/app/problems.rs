use super::*;

impl App {
    /// /problems manager keys: ↑↓/j k and 1-9 pick a row, enter puts a fix request for it
    /// in the input (nothing is sent), y copies the list, x clears it, esc/q closes. `/`
    /// steps the manager aside so a typed command still reaches the input box.
    pub(super) fn problems_key(&mut self, k: crossterm::event::KeyEvent) -> bool {
        let n = self.problem_count();
        let sel = self.problems_sel.min(n.saturating_sub(1));
        match k.code {
            KeyCode::Esc | KeyCode::Char('q') => self.close_problems(),
            KeyCode::Up | KeyCode::Char('k') => self.problems_sel = sel.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => {
                self.problems_sel = (sel + 1).min(n.saturating_sub(1))
            }
            KeyCode::Char(c @ '1'..='9') => {
                let i = c as usize - '1' as usize;
                if i < n {
                    self.problems_sel = i;
                }
            }
            KeyCode::Enter if n > 0 => {
                let text = self.problem_at(sel).map(|(f, p)| {
                    tr!(
                        "请修复 @{}#{}：{}" | "Please fix @{}#{}: {}",
                        f.file,
                        p.line,
                        p.message
                    )
                });
                if let Some(text) = text {
                    self.close_problems();
                    self.input = text.chars().collect();
                    self.cursor = self.input.len();
                }
            }
            KeyCode::Char('y') => {
                let text = self
                    .problem_rows()
                    .iter()
                    .map(|(t, _)| t.as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
                match self.copy_to_clipboard(&text) {
                    Ok(()) => self.toast(tr!("已复制 {n} 条诊断" | "Copied {n} diagnostics")),
                    Err(e) => self.push(tr!("复制失败：{e}" | "Copy failed: {e}"), Tone::Error),
                }
            }
            KeyCode::Char('/') => {
                self.close_problems();
                return false;
            }
            KeyCode::Char('x') => {
                self.problems.clear();
                self.problems_sel = 0;
                self.problems_rows.clear();
            }
            _ => {}
        }
        true
    }

    /// Rows the /problems manager takes inside the input box: one per diagnostic (twelve
    /// visible at most) plus its bulk row, never more than a third of the screen.
    pub(super) fn problems_manage_height(&self, term_h: u16) -> u16 {
        if !self.problems_manage {
            return 0;
        }
        (self.problem_count().min(12) as u16 + 1)
            .min(term_h / 3)
            .max(3)
    }

    /// Every problem on one line: `file:line:col  ✗ message`, files by name, errors first.
    pub(super) fn problem_rows(&self) -> Vec<(String, Severity)> {
        self.problems
            .iter()
            .flat_map(|f| {
                f.items.iter().map(move |p| {
                    (
                        format!(
                            "{}:{}:{}  {} {}",
                            f.file,
                            p.line,
                            p.col,
                            p.severity.icon(self.ascii),
                            p.message
                        ),
                        p.severity,
                    )
                })
            })
            .collect()
    }

    pub(super) fn problem_count(&self) -> usize {
        self.problems.iter().map(|f| f.items.len()).sum()
    }

    /// (errors, warnings) over every file
    pub(super) fn problem_counts(&self) -> (usize, usize) {
        self.problems
            .iter()
            .flat_map(|f| f.items.iter())
            .fold((0, 0), |(e, w), p| match p.severity {
                Severity::Error => (e + 1, w),
                Severity::Warning => (e, w + 1),
                Severity::Info | Severity::Hint => (e, w),
            })
    }

    /// The file and problem at row `idx` of the flattened list.
    pub(super) fn problem_at(&self, idx: usize) -> Option<(&FileProblems, &Problem)> {
        let mut i = idx;
        for f in &self.problems {
            if i < f.items.len() {
                return Some((f, &f.items[i]));
            }
            i -= f.items.len();
        }
        None
    }

    pub(super) fn close_problems(&mut self) {
        self.problems_manage = false;
        self.problems_rows.clear();
        self.problems_fill_buttons.clear();
    }
}
