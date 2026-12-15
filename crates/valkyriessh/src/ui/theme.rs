//! Built-in colour themes.
//!
//! A [`Theme`] is a flat collection of named [`ratatui::style::Color`] values
//! that the UI layer reads at render time.  There are four built-in palettes:
//!
//! | Name      | Character                               |
//! |-----------|---------------------------------------- |
//! | `default` | Neutral blue/cyan — matches most terms  |
//! | `dracula` | Purple/pink/green — Dracula palette     |
//! | `nord`    | Arctic blues/teals — Nord palette       |
//! | `gruvbox` | Warm amber/orange — Gruvbox retro       |
//!
//! Usage:
//! ```ignore
//! let theme = Theme::from_name("dracula");
//! let badge_style = Style::default().fg(theme.key_badge_fg).bg(theme.key_badge_bg);
//! ```

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Span;

use valkyriessh_core::config::app_config::ThresholdConfig;
use valkyriessh_core::ssh::metrics::{threshold_level_with, ThresholdLevel};

/// Returns the display colour for a metric percentage against the configured
/// warn/crit pair from the `[thresholds]` config section (issue #53), using
/// ValkyrieSSH's truecolor emerald/amber/coral palette so bars stay crisp and
/// consistent across dark terminal themes.
pub fn threshold_color_with(percent: f64, thresholds: &ThresholdConfig) -> Color {
    level_color(threshold_level_with(
        percent,
        f64::from(thresholds.warn_percent),
        f64::from(thresholds.crit_percent),
    ))
}

/// Maps a severity level onto the truecolor metric palette.
fn level_color(level: ThresholdLevel) -> Color {
    match level {
        ThresholdLevel::Ok => Color::Rgb(52, 211, 153), // emerald (#34d399)
        ThresholdLevel::Warn => Color::Rgb(251, 191, 36), // amber (#fbbf24)
        ThresholdLevel::Crit => Color::Rgb(248, 113, 113), // coral (#f87171)
    }
}

/// Renders the `⚔ VALKYRIESSH` title with a smooth electric cyan -> violet gradient.
pub fn brand_gradient_spans() -> Vec<Span<'static>> {
    const TITLE: &str = "VALKYRIESSH";
    let (r0, g0, b0) = (34.0_f32, 211.0_f32, 238.0_f32); // #22d3ee
    let (r1, g1, b1) = (167.0_f32, 139.0_f32, 250.0_f32); // #a78bfa
    let chars: Vec<char> = TITLE.chars().collect();
    let last = (chars.len().saturating_sub(1)).max(1) as f32;

    let mut spans = Vec::with_capacity(chars.len() + 2);
    spans.push(Span::styled(
        " ⚔ ",
        Style::default()
            .fg(Color::Rgb(34, 211, 238))
            .add_modifier(Modifier::BOLD),
    ));
    for (i, ch) in chars.into_iter().enumerate() {
        let t = i as f32 / last;
        let r = (r0 + (r1 - r0) * t).round() as u8;
        let g = (g0 + (g1 - g0) * t).round() as u8;
        let b = (b0 + (b1 - b0) * t).round() as u8;
        spans.push(Span::styled(
            ch.to_string(),
            Style::default()
                .fg(Color::Rgb(r, g, b))
                .add_modifier(Modifier::BOLD),
        ));
    }
    spans.push(Span::raw(" "));
    spans
}

/// A colour palette used throughout the TUI.
///
/// All render functions receive `&ViewState`, which carries the active theme,
/// so the palette flows through without any extra parameters.
#[derive(Debug, Clone)]
pub struct Theme {
    // Core colors
    /// Primary accent — selected card borders, active tab highlights.
    pub accent: Color,
    /// Secondary highlight — active pane borders, emphasis text.
    pub highlight: Color,
    /// Default inactive border colour.
    pub border: Color,
    /// Background of the selected list item / card header.
    pub selected_bg: Color,
    /// Screen / section title colour.
    pub title: Color,

    // Status bar colors
    /// Background of key-hint badges in the status bar (`[q]`).
    pub key_badge_bg: Color,
    /// Foreground of key-hint badges (high-contrast, usually near-black).
    pub key_badge_fg: Color,
    /// Foreground of the descriptive text after each badge.
    pub hint_fg: Color,
    /// Foreground of `│` separators in the status bar.
    pub separator_fg: Color,

    // Popup and form colors
    /// Popup border color (general purpose).
    pub popup_border: Color,
    /// Success popup border (confirmations, successful operations).
    pub success_border: Color,
    /// Warning popup border (important actions).
    pub warning_border: Color,
    /// Error/danger popup border (deletions, errors).
    pub danger_border: Color,
    /// Form input foreground (focused).
    pub form_focused_fg: Color,

    // Text colors
    /// Primary text color.
    pub text_primary: Color,
    /// Secondary/dimmed text color.
    pub text_secondary: Color,
    /// Muted/disabled text color.
    pub text_muted: Color,
    /// Error text color.
    pub text_error: Color,
    /// Success text color.
    pub text_success: Color,
    /// Warning text color.
    pub text_warning: Color,
}

impl Theme {
    // ------------------------------------------------------------------
    // Built-in palettes
    // ------------------------------------------------------------------

    /// ValkyrieSSH palette — obsidian slate with electric cyan and violet accents.
    pub fn default_theme() -> Self {
        Self {
            // Core colors
            accent: Color::Rgb(34, 211, 238), // electric cyan (#22d3ee)
            highlight: Color::Rgb(167, 139, 250), // electric violet (#a78bfa)
            border: Color::Rgb(49, 64, 96),   // slate border
            selected_bg: Color::Rgb(25, 34, 54), // elevated obsidian (#192236)
            title: Color::Rgb(232, 240, 255), // ice white (#e8f0ff)

            // Status bar colors
            key_badge_bg: Color::Rgb(34, 211, 238),
            key_badge_fg: Color::Rgb(7, 11, 20),
            hint_fg: Color::Rgb(139, 155, 184),
            separator_fg: Color::Rgb(49, 64, 96),

            // Popup and form colors
            popup_border: Color::Rgb(167, 139, 250),
            success_border: Color::Rgb(52, 211, 153),
            warning_border: Color::Rgb(251, 191, 36),
            danger_border: Color::Rgb(248, 113, 113),
            form_focused_fg: Color::Rgb(7, 11, 20),

            // Text colors
            text_primary: Color::Rgb(232, 240, 255),
            text_secondary: Color::Rgb(139, 155, 184),
            text_muted: Color::Rgb(100, 116, 139),
            text_error: Color::Rgb(248, 113, 113),
            text_success: Color::Rgb(52, 211, 153),
            text_warning: Color::Rgb(251, 191, 36),
        }
    }

    /// Dracula — purple / pink / green.
    ///
    /// Reference: <https://draculatheme.com/contribute>
    pub fn dracula() -> Self {
        Self {
            // Core colors
            accent: Color::Rgb(189, 147, 249),    // purple
            highlight: Color::Rgb(255, 121, 198), // pink
            border: Color::Rgb(68, 71, 90),       // selection (dark bg)
            selected_bg: Color::Rgb(68, 71, 90),
            title: Color::Rgb(80, 250, 123), // green

            // Status bar colors
            key_badge_bg: Color::Rgb(189, 147, 249), // purple
            key_badge_fg: Color::Rgb(40, 42, 54),    // background
            hint_fg: Color::Rgb(248, 248, 242),      // foreground
            separator_fg: Color::Rgb(68, 71, 90),

            // Popup and form colors
            popup_border: Color::Rgb(189, 147, 249), // purple
            success_border: Color::Rgb(80, 250, 123), // green
            warning_border: Color::Rgb(241, 250, 140), // yellow
            danger_border: Color::Rgb(255, 85, 85),  // red
            form_focused_fg: Color::Rgb(40, 42, 54),

            // Text colors
            text_primary: Color::Rgb(248, 248, 242), // foreground
            text_secondary: Color::Rgb(98, 114, 164), // comment
            text_muted: Color::Rgb(68, 71, 90),
            text_error: Color::Rgb(255, 85, 85),     // red
            text_success: Color::Rgb(80, 250, 123),  // green
            text_warning: Color::Rgb(241, 250, 140), // yellow
        }
    }

    /// Nord — arctic blues and teals.
    ///
    /// Reference: <https://www.nordtheme.com/docs/colors-and-palettes>
    pub fn nord() -> Self {
        Self {
            // Core colors
            accent: Color::Rgb(136, 192, 208), // nord8  (frost light)
            highlight: Color::Rgb(129, 161, 193), // nord9  (frost mid)
            border: Color::Rgb(59, 66, 82),    // nord1  (dark bg)
            selected_bg: Color::Rgb(67, 76, 94), // nord2
            title: Color::Rgb(143, 188, 187),  // nord7  (teal)

            // Status bar colors
            key_badge_bg: Color::Rgb(136, 192, 208), // nord8
            key_badge_fg: Color::Rgb(46, 52, 64),    // nord0  (darkest bg)
            hint_fg: Color::Rgb(216, 222, 233),      // nord4  (light fg)
            separator_fg: Color::Rgb(76, 86, 106),   // nord3

            // Popup and form colors
            popup_border: Color::Rgb(136, 192, 208), // nord8
            success_border: Color::Rgb(163, 190, 140), // nord14 (green)
            warning_border: Color::Rgb(235, 203, 139), // nord13 (yellow)
            danger_border: Color::Rgb(191, 97, 106), // nord11 (red)
            form_focused_fg: Color::Rgb(46, 52, 64),

            // Text colors
            text_primary: Color::Rgb(236, 239, 244), // nord6 (snow)
            text_secondary: Color::Rgb(216, 222, 233), // nord4
            text_muted: Color::Rgb(76, 86, 106),     // nord3
            text_error: Color::Rgb(191, 97, 106),    // nord11 (red)
            text_success: Color::Rgb(163, 190, 140), // nord14 (green)
            text_warning: Color::Rgb(235, 203, 139), // nord13 (yellow)
        }
    }

    /// Gruvbox — warm amber/orange retro palette.
    ///
    /// Reference: <https://github.com/morhetz/gruvbox>
    pub fn gruvbox() -> Self {
        Self {
            // Core colors
            accent: Color::Rgb(250, 189, 47),    // bright yellow
            highlight: Color::Rgb(254, 128, 25), // bright orange
            border: Color::Rgb(80, 73, 69),      // bg2
            selected_bg: Color::Rgb(80, 73, 69),
            title: Color::Rgb(184, 187, 38), // bright green

            // Status bar colors
            key_badge_bg: Color::Rgb(215, 153, 33), // yellow
            key_badge_fg: Color::Rgb(40, 40, 40),   // bg hard
            hint_fg: Color::Rgb(235, 219, 178),     // fg1
            separator_fg: Color::Rgb(102, 92, 84),  // bg4

            // Popup and form colors
            popup_border: Color::Rgb(215, 153, 33),   // yellow
            success_border: Color::Rgb(184, 187, 38), // green
            warning_border: Color::Rgb(250, 189, 47), // bright yellow
            danger_border: Color::Rgb(251, 73, 52),   // red
            form_focused_fg: Color::Rgb(40, 40, 40),

            // Text colors
            text_primary: Color::Rgb(251, 241, 199),   // fg0
            text_secondary: Color::Rgb(213, 196, 161), // fg2
            text_muted: Color::Rgb(102, 92, 84),       // bg4
            text_error: Color::Rgb(251, 73, 52),       // red
            text_success: Color::Rgb(184, 187, 38),    // green
            text_warning: Color::Rgb(250, 189, 47),    // bright yellow
        }
    }

    // ------------------------------------------------------------------
    // Factory
    // ------------------------------------------------------------------

    /// Constructs the appropriate theme from a config name string.
    ///
    /// | `name`      | Result               |
    /// |-------------|----------------------|
    /// | `"default"` | [`Self::default_theme`] |
    /// | `"dracula"` | [`Self::dracula`]    |
    /// | `"nord"`    | [`Self::nord`]       |
    /// | `"gruvbox"` | [`Self::gruvbox`]    |
    /// | anything else | [`Self::default_theme`] |
    pub fn from_name(name: &str) -> Self {
        match name {
            "dracula" => Self::dracula(),
            "nord" => Self::nord(),
            "gruvbox" => Self::gruvbox(),
            _ => Self::default_theme(),
        }
    }
}

impl Default for Theme {
    fn default() -> Self {
        Self::default_theme()
    }
}
