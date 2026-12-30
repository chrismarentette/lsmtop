//! Unified button doctrine (maintainer 2026-11-07): every on-screen "button" is a
//! bracketed key like `[ line ]` and carries a SUBTLE highlight at all times
//! so it reads as pressable; the selected state uses the blue-and-white combo
//! of the app title bar. One source of those styles — no screen may invent
//! its own button colours.
use crate::ui::theme::Theme;
use ratatui::style::{Color, Modifier, Style};

/// The app title bar blue — THE selection colour, everywhere.
pub const TITLE_BLUE: Color = Color::Rgb(9, 84, 170);

/// Header bar style (title bar AND every consistent page title).
pub fn header() -> Style {
    header_with(&Theme::console())
}

pub fn header_with(theme: &Theme) -> Style {
    Style::default()
        .bg(theme.header_bg)
        .fg(theme.header_fg)
        .add_modifier(Modifier::BOLD)
}

/// A bracketed button at rest: lit block so buttons never masquerade as plain text.
pub fn button() -> Style {
    button_with(&Theme::console())
}

pub fn button_with(theme: &Theme) -> Style {
    Style::default().fg(theme.button_fg).bg(theme.button_bg)
}

/// The selected / active button: REVERSED over the theme's header selection bg.
pub fn button_active() -> Style {
    button_active_with(&Theme::console())
}

pub fn button_active_with(theme: &Theme) -> Style {
    button_with(theme)
        .bg(theme.header_bg)
        .add_modifier(Modifier::REVERSED)
        .add_modifier(Modifier::BOLD)
}

/// Row-focus indicator (the label of the row the ring sits on).
pub fn focus_label() -> Style {
    focus_label_with(&Theme::console())
}

pub fn focus_label_with(theme: &Theme) -> Style {
    Style::default()
        .fg(theme.header_fg)
        .bg(theme.header_bg)
        .add_modifier(Modifier::BOLD)
}

/// The [ + ] button: normal button combo.
pub fn plus(pressed: bool) -> Style {
    plus_with(pressed, &Theme::console())
}

pub fn plus_with(pressed: bool, theme: &Theme) -> Style {
    if pressed {
        button_active_with(theme)
    } else {
        button_with(theme)
    }
}

/// The [ - ] button: same normal combo, no red ink.
pub fn minus(pressed: bool) -> Style {
    minus_with(pressed, &Theme::console())
}

pub fn minus_with(pressed: bool, theme: &Theme) -> Style {
    if pressed {
        button_active_with(theme)
    } else {
        button_with(theme)
    }
}

/// A disabled button: dim, never lit — the block stays so the layout holds.
pub fn button_disabled() -> Style {
    button_disabled_with(&Theme::console())
}

pub fn button_disabled_with(theme: &Theme) -> Style {
    Style::default()
        .fg(theme.dim)
        .bg(theme.surface)
        .add_modifier(Modifier::DIM)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::style::Modifier;

    // The unified button doctrine (maintainer 2026-11-07), locked: buttons are
    // blue/white ONLY — no red/green ink — and pressed state is the title
    // blue REVERSED over white.

    #[test]
    fn header_is_the_title_bar() {
        let s = header();
        assert_eq!(s.bg, Some(TITLE_BLUE));
        assert_eq!(s.fg, Some(Color::White));
        assert!(s.add_modifier.contains(Modifier::BOLD));
    }

    #[test]
    fn button_at_rest_is_always_lit() {
        let s = button();
        assert_eq!(s.fg, Some(Color::White));
        assert_eq!(s.bg, Some(Color::Blue)); // never plain: reads as pressable
    }

    #[test]
    fn button_active_is_the_reversed_title_combo() {
        let s = button_active();
        assert_eq!(s.bg, Some(TITLE_BLUE));
        assert!(s.add_modifier.contains(Modifier::REVERSED)); // harness-safe
        assert!(s.add_modifier.contains(Modifier::BOLD));
    }

    #[test]
    fn focus_label_is_the_quieter_sibling() {
        let s = focus_label();
        assert_eq!(s.fg, Some(Color::White));
        assert_eq!(s.bg, Some(TITLE_BLUE));
        assert!(!s.add_modifier.contains(Modifier::REVERSED));
    }

    #[test]
    fn plus_minus_share_the_neutral_doctrine() {
        // no special green/red ink; pressed == active combo, rest == button
        assert_eq!(plus(false), button());
        assert_eq!(minus(false), button());
        for pressed in [plus(true), minus(true)] {
            assert_eq!(pressed, button_active());
        }
        for s in [button(), button_active(), plus(false), minus(false), plus(true), minus(true)] {
            assert!(!matches!(s.fg, Some(Color::Red | Color::Green | Color::LightRed | Color::LightGreen)));
            assert!(!matches!(s.bg, Some(Color::Red | Color::Green | Color::LightRed | Color::LightGreen)));
        }
    }

    #[test]
    fn disabled_keeps_the_block_shape() {
        let s = button_disabled();
        assert_eq!(s.fg, Some(Color::DarkGray));
        assert!(s.add_modifier.contains(Modifier::DIM));
    }
}
