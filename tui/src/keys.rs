use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde_json::Value;

#[derive(Clone, Copy, PartialEq)]
pub enum Action {
    ExpandTools,
    EditLast,
    Newline,
    Interrupt,
    ClearInput,
    ScrollUp,
    ScrollDown,
    PageUp,
    PageDown,
    PromptPrev,
    PromptNext,
    FoldTurn,
    FoldRun,
    /// push the draft onto the stash stack, or pop the newest into an empty box: Ctrl+S
    Stash,
    /// send the box as it is, in Vim mode too; while a turn runs it queues: Alt+S
    Send,
}

impl Action {
    pub fn name(self) -> &'static str {
        match self {
            Action::ExpandTools => "expandTools",
            Action::EditLast => "editLast",
            Action::Newline => "newline",
            Action::Interrupt => "interrupt",
            Action::ClearInput => "clearInput",
            Action::ScrollUp => "scrollUp",
            Action::ScrollDown => "scrollDown",
            Action::PageUp => "pageUp",
            Action::PageDown => "pageDown",
            Action::PromptPrev => "promptPrev",
            Action::PromptNext => "promptNext",
            Action::FoldTurn => "foldTurn",
            Action::FoldRun => "foldRun",
            Action::Stash => "stash",
            Action::Send => "send",
        }
    }
}

impl std::fmt::Display for Binding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.modifiers.contains(KeyModifiers::CONTROL) {
            write!(f, "ctrl+")?;
        }
        if self.modifiers.contains(KeyModifiers::ALT) {
            write!(f, "alt+")?;
        }
        if self.modifiers.contains(KeyModifiers::SHIFT) {
            write!(f, "shift+")?;
        }
        match self.code {
            KeyCode::Char(c) => write!(f, "{c}"),
            KeyCode::Enter => write!(f, "enter"),
            KeyCode::Up => write!(f, "up"),
            KeyCode::Down => write!(f, "down"),
            KeyCode::PageUp => write!(f, "pageup"),
            KeyCode::PageDown => write!(f, "pagedown"),
            KeyCode::Esc => write!(f, "esc"),
            other => write!(f, "{other:?}"),
        }
    }
}

struct Binding {
    code: KeyCode,
    modifiers: KeyModifiers,
}

impl Binding {
    fn parse(value: &str) -> Option<Self> {
        let mut modifiers = KeyModifiers::NONE;
        let normalized = value.trim().to_ascii_lowercase();
        let mut parts = normalized.split('+').collect::<Vec<_>>();
        let key = parts.pop()?;
        for part in parts {
            match part.trim() {
                "ctrl" | "control" => modifiers |= KeyModifiers::CONTROL,
                "alt" => modifiers |= KeyModifiers::ALT,
                "shift" => modifiers |= KeyModifiers::SHIFT,
                _ => return None,
            }
        }
        let code = match key.trim() {
            "esc" => KeyCode::Esc,
            "enter" => KeyCode::Enter,
            "up" => KeyCode::Up,
            "down" => KeyCode::Down,
            "left" => KeyCode::Left,
            "right" => KeyCode::Right,
            "pageup" => KeyCode::PageUp,
            "pagedown" => KeyCode::PageDown,
            "home" => KeyCode::Home,
            "end" => KeyCode::End,
            "space" => KeyCode::Char(' '),
            "tab" => KeyCode::Tab,
            "backspace" => KeyCode::Backspace,
            "delete" => KeyCode::Delete,
            one if one.chars().count() == 1 => KeyCode::Char(one.chars().next()?),
            _ => return None,
        };
        Some(Self { code, modifiers })
    }

    fn matches(&self, key: KeyEvent) -> bool {
        self.code == key.code && self.modifiers == key.modifiers
    }
}

pub struct Keymap {
    bindings: [(Action, Binding); 15],
}

impl Keymap {
    /// human-readable (action, key) pairs for /keymap
    pub fn summary(&self) -> Vec<(&'static str, String)> {
        self.bindings
            .iter()
            .map(|(action, binding)| (action.name(), binding.to_string()))
            .collect()
    }

    pub fn from_json(config: Option<&Value>) -> Self {
        let ctrl = |c| Binding {
            code: KeyCode::Char(c),
            modifiers: KeyModifiers::CONTROL,
        };
        let plain = |code| Binding {
            code,
            modifiers: KeyModifiers::NONE,
        };
        let alt = |c| Binding {
            code: KeyCode::Char(c),
            modifiers: KeyModifiers::ALT,
        };
        let mut keys = Self {
            bindings: [
                (Action::ExpandTools, ctrl('o')),
                (Action::EditLast, alt('e')),
                (
                    Action::Newline,
                    Binding {
                        code: KeyCode::Enter,
                        modifiers: KeyModifiers::ALT,
                    },
                ),
                (Action::Interrupt, ctrl('c')),
                (Action::ClearInput, plain(KeyCode::Esc)),
                (Action::ScrollUp, plain(KeyCode::Up)),
                (Action::ScrollDown, plain(KeyCode::Down)),
                (Action::PageUp, plain(KeyCode::PageUp)),
                (Action::PageDown, plain(KeyCode::PageDown)),
                (
                    Action::PromptPrev,
                    Binding {
                        code: KeyCode::Up,
                        modifiers: KeyModifiers::ALT,
                    },
                ),
                (
                    Action::PromptNext,
                    Binding {
                        code: KeyCode::Down,
                        modifiers: KeyModifiers::ALT,
                    },
                ),
                (Action::FoldTurn, alt('f')),
                (Action::FoldRun, alt('g')),
                (Action::Stash, ctrl('s')),
                (Action::Send, alt('s')),
            ],
        };
        let names = [
            "expandTools",
            "editLast",
            "newline",
            "interrupt",
            "clearInput",
            "scrollUp",
            "scrollDown",
            "pageUp",
            "pageDown",
            "promptPrev",
            "promptNext",
            "foldTurn",
            "foldRun",
            "stash",
            "send",
        ];
        if let Some(object) = config.and_then(Value::as_object) {
            for (slot, name) in keys.bindings.iter_mut().zip(names) {
                if let Some(binding) = object
                    .get(name)
                    .and_then(Value::as_str)
                    .and_then(Binding::parse)
                {
                    slot.1 = binding;
                }
            }
        }
        keys
    }

    pub fn matches(&self, action: Action, key: KeyEvent) -> bool {
        let custom = self
            .bindings
            .iter()
            .any(|(a, b)| *a == action && b.matches(key));
        custom
            || (matches!(action, Action::Interrupt)
                && key.code == KeyCode::Char('c')
                && key.modifiers == KeyModifiers::CONTROL)
            // Shift+Enter always inserts a newline; terminals only report it
            // distinctly with the Kitty keyboard protocol (main.rs turns it on)
            || (matches!(action, Action::Newline)
                && key.code == KeyCode::Enter
                && key.modifiers == KeyModifiers::SHIFT)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use serde_json::json;

    #[test]
    fn shift_enter_is_a_newline_even_when_newline_is_rebound() {
        let shift_enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT);
        assert!(Keymap::from_json(None).matches(Action::Newline, shift_enter));
        let rebound = Keymap::from_json(Some(&json!({ "newline": "ctrl+j" })));
        assert!(rebound.matches(Action::Newline, shift_enter));
        assert!(!rebound.matches(Action::Newline, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)));
    }

    #[test]
    fn ctrl_s_stashes_and_alt_s_sends_unless_rebound() {
        let ctrl_s = KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL);
        let alt_s = KeyEvent::new(KeyCode::Char('s'), KeyModifiers::ALT);
        let keys = Keymap::from_json(None);
        assert!(keys.matches(Action::Stash, ctrl_s) && !keys.matches(Action::Stash, alt_s));
        assert!(keys.matches(Action::Send, alt_s) && !keys.matches(Action::Send, ctrl_s));
        // the old arrangement is one config line away
        let old = Keymap::from_json(Some(&json!({ "send": "ctrl+s", "stash": "alt+s" })));
        assert!(old.matches(Action::Send, ctrl_s) && old.matches(Action::Stash, alt_s));
        assert!(!old.matches(Action::Send, alt_s) && !old.matches(Action::Stash, ctrl_s));
    }

    #[test]
    fn defaults_match_existing_bindings() {
        let keys = Keymap::from_json(None);
        assert!(keys.matches(
            Action::ExpandTools,
            KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL)
        ));
        assert!(keys.matches(
            Action::Newline,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT)
        ));
        assert!(keys.matches(
            Action::Interrupt,
            KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)
        ));
        assert!(keys.matches(
            Action::ClearInput,
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)
        ));
        assert!(keys.matches(
            Action::PageUp,
            KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE)
        ));
    }

    #[test]
    fn custom_binding_replaces_default_but_ctrl_c_interrupt_is_safe() {
        let keys = Keymap::from_json(Some(
            &json!({ "expandTools": "ctrl+u", "interrupt": "ctrl+x" }),
        ));
        assert!(keys.matches(
            Action::ExpandTools,
            KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL)
        ));
        assert!(!keys.matches(
            Action::ExpandTools,
            KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL)
        ));
        assert!(keys.matches(
            Action::Interrupt,
            KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL)
        ));
        assert!(keys.matches(
            Action::Interrupt,
            KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)
        ));
    }

    #[test]
    fn malformed_values_fall_back_to_defaults() {
        let keys = Keymap::from_json(Some(
            &json!({ "expandTools": "not a key", "newline": 42, "unknown": "ctrl+z" }),
        ));
        assert!(keys.matches(
            Action::ExpandTools,
            KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL)
        ));
        assert!(keys.matches(
            Action::Newline,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT)
        ));
    }
}
