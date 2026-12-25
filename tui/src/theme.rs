use ratatui::style::{Color, Modifier, Style};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Text,
    Muted,
    Thinking,
    User,
    Success,
    Warning,
    Error,
    Selected,
    Badge,
    /// an inline clickable button in a list row (`[改]` `[并入]` `[删]` in the queue
    /// manager, `[执行]` in /todo, `[填入]` in /problems): the accent as foreground
    /// text, never a filled block — a white chip inside the input box hurts the eyes
    Button,
    /// a /subagent's dispatch and write-back lines: set apart from the main agent's text
    Subagent,
}

/// Every tone the theme can style. A test walks this list so a new tone cannot ship
/// without both a dark and a light answer.
pub const TONES: &[Tone] = &[
    Tone::Text,
    Tone::Muted,
    Tone::Thinking,
    Tone::User,
    Tone::Success,
    Tone::Warning,
    Tone::Error,
    Tone::Selected,
    Tone::Badge,
    Tone::Button,
    Tone::Subagent,
];

#[derive(Clone, Copy)]
pub struct Theme {
    pub light: bool,
}

impl Theme {
    pub fn dark() -> Self {
        Self { light: false }
    }

    pub fn light() -> Self {
        Self { light: true }
    }

    /// `auto` trusts the terminal's OSC 11 answer (`osc11`), then `COLORFGBG`.
    pub fn resolve(setting: Option<&str>, colorfgbg: Option<&str>, osc11: Option<bool>) -> Self {
        match setting {
            Some("light") => Self::light(),
            Some("auto") if osc11 == Some(true) => Self::light(),
            Some("auto") if osc11 == Some(false) => Self::dark(),
            Some("auto")
                if colorfgbg
                    .and_then(|v| v.rsplit(';').next())
                    .and_then(|v| v.parse::<u16>().ok())
                    .is_some_and(|bg| matches!(bg, 7 | 15 | 255)) =>
            {
                Self::light()
            }
            _ => Self::dark(),
        }
    }

    /// The user-message bubble: the line's own fg over a contrasty bg + bold, so
    /// it never blends into the agent's text. Wrapped rows all carry it, forming
    /// one rectangle hugging the right margin.
    pub fn user_bubble(self, base: Style, fill: bool) -> Style {
        // default: border only, no tinted background (config bubbleFill)
        if !fill {
            return base;
        }
        if self.light {
            base.bg(Color::Rgb(205, 222, 240))
                .add_modifier(Modifier::BOLD)
        } else {
            base.bg(Color::Rgb(31, 58, 78)).add_modifier(Modifier::BOLD)
        }
    }

    /// The input block's tint: one step off the terminal background.
    pub fn input_bg(self) -> Color {
        if self.light { Color::Rgb(236, 236, 236) } else { Color::Rgb(30, 30, 30) }
    }

    /// Accent for a permission mode (input bar, info row): plan orange, confirm
    /// purple, auto red, readonly gray, ask blue. Plan wins: it vetoes writes whatever the mode says.
    pub fn mode_color(self, mode: &str, plan: bool) -> Color {
        let pick = |dark: (u8, u8, u8), light: (u8, u8, u8)| {
            let (r, g, b) = if self.light { light } else { dark };
            Color::Rgb(r, g, b)
        };
        if plan {
            return pick((245, 167, 110), (190, 100, 20));
        }
        match mode {
            "confirm" => pick((198, 120, 221), (150, 60, 180)),
            "auto" => pick((224, 108, 117), (190, 40, 50)),
            "readonly" => pick((140, 140, 140), (110, 110, 110)),
            _ => pick((97, 175, 239), (30, 100, 200)),
        }
    }

    /// A clickable markdown link: a filled accent chip, not just coloured text, so it
    /// catches the eye whatever the line's own tone (the user bubble is cyan already).
    pub fn link(self) -> Style {
        let (fg, bg) = if self.light {
            (Color::White, Color::Blue)
        } else {
            (Color::Black, Color::Cyan)
        };
        Style::new()
            .fg(fg)
            .bg(bg)
            .add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
    }

    pub fn style(self, tone: Tone) -> Style {
        match (self.light, tone) {
            (_, Tone::Muted) => Style::new().fg(Color::DarkGray),
            (_, Tone::Thinking) => Style::new()
                .fg(Color::DarkGray)
                .add_modifier(Modifier::ITALIC),
            (false, Tone::User) => Style::new().fg(Color::Cyan),
            (true, Tone::User) => Style::new().fg(Color::Blue),
            (_, Tone::Success) => Style::new().fg(Color::Green),
            (false, Tone::Warning) => Style::new().fg(Color::Yellow),
            (true, Tone::Warning) => Style::new().fg(Color::Rgb(150, 90, 0)),
            (_, Tone::Error) => Style::new().fg(Color::Red),
            (false, Tone::Subagent) => Style::new().fg(Color::Rgb(170, 150, 240)),
            (true, Tone::Subagent) => Style::new().fg(Color::Rgb(100, 70, 180)),
            (false, Tone::Selected) => Style::new().add_modifier(Modifier::BOLD),
            (true, Tone::Selected) => Style::new().fg(Color::Black).add_modifier(Modifier::BOLD),
            (false, Tone::Badge) => Style::new().fg(Color::Black).bg(Color::White),
            (true, Tone::Badge) => Style::new().fg(Color::White).bg(Color::Black),
            // a button, not a badge: the accent's colour as text, no filled background
            (_, Tone::Button) => Style::new()
                .fg(if self.light { Color::Blue } else { Color::Cyan })
                .add_modifier(Modifier::BOLD),
            (true, Tone::Text) => Style::new().fg(Color::Black),
            (false, Tone::Text) => Style::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_explicit_and_fallback_themes() {
        assert!(!Theme::resolve(Some("dark"), Some("0;15"), None).light);
        assert!(Theme::resolve(Some("light"), Some("15;0"), None).light);
        assert!(!Theme::resolve(Some("bogus"), Some("0;15"), None).light);
        assert!(!Theme::resolve(None, Some("0;15"), None).light);
    }

    #[test]
    fn auto_uses_light_terminal_backgrounds() {
        for value in [Some("0;7"), Some("0;15"), Some("0;255")] {
            assert!(Theme::resolve(Some("auto"), value, None).light);
        }
        for value in [Some("15;0"), Some("0;8"), Some("junk"), None] {
            assert!(!Theme::resolve(Some("auto"), value, None).light);
        }
    }

    /// The list-row buttons ([并入] [改] [删] [执行] [填入]) are text, not filled chips:
    /// a white block inside the input box is glaring. Only the status-bar Badge keeps a
    /// background, and only where the bar itself is a chip.
    #[test]
    fn button_tone_is_foreground_only_in_both_themes() {
        for theme in [Theme::dark(), Theme::light()] {
            let s = theme.style(Tone::Button);
            assert!(s.fg.is_some(), "a button needs a colour");
            assert_eq!(s.bg, None, "a button must not fill its background");
            assert!(s.add_modifier.contains(Modifier::BOLD));
        }
        // and the badge still fills — that is what separates the two
        let s = Theme::dark().style(Tone::Badge);
        assert!(s.bg.is_some());
    }

    /// A markdown link is a filled chip — fg and bg set, bold and underlined — so it
    /// stands out from body text and from the cyan user bubble alike, in both themes.
    #[test]
    fn link_style_fills_its_background_and_underlines() {
        for theme in [Theme::dark(), Theme::light()] {
            let s = theme.link();
            assert!(s.fg.is_some(), "a link needs a text colour");
            assert!(s.bg.is_some(), "a link fills its background");
            assert!(s.fg != s.bg, "the label must contrast with its chip");
            assert!(s.add_modifier.contains(Modifier::BOLD));
            assert!(s.add_modifier.contains(Modifier::UNDERLINED));
        }
    }

    /// Every tone answers in both themes (a new tone added to the enum shows up here)
    #[test]
    fn every_tone_styles_in_both_themes() {
        for theme in [Theme::dark(), Theme::light()] {
            for tone in TONES {
                let _ = theme.style(*tone);
            }
        }
    }
}
