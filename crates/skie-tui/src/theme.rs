//! The desktop app's colours, for a terminal.
//!
//! The same three palettes with the same values, chosen by the same Appearance setting. As there,
//! every colour is a function that looks at the palette in use, which is one for the whole
//! program. Terminals differ in what they can show, so a colour becomes exact, the nearest of 256,
//! one of the terminal's own 16, or none at all (`NO_COLOR`).

use std::ffi::OsStr;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU8, Ordering};

use ratatui::style::{Color, Modifier, Style};
use ratatui::widgets::{Block, BorderType};

/// One of Skie's palettes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Palette {
    /// Grays with a violet accent.
    Dark,
    /// The same on white.
    Light,
    /// Pastels on black.
    Neon,
}

/// What the terminal can show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Depth {
    /// Any colour.
    Exact,
    /// The 256 of xterm.
    Indexed,
    /// Its own 16, on its own background.
    Basic,
    /// No colours are wanted; bold and reversed text have to do.
    Mono,
}

static PALETTE: AtomicU8 = AtomicU8::new(0);
static DEPTH: AtomicU8 = AtomicU8::new(0);

fn palette() -> Palette {
    match PALETTE.load(Ordering::Relaxed) {
        1 => Palette::Light,
        2 => Palette::Neon,
        _ => Palette::Dark,
    }
}

fn depth() -> Depth {
    match DEPTH.load(Ordering::Relaxed) {
        1 => Depth::Indexed,
        2 => Depth::Basic,
        3 => Depth::Mono,
        _ => Depth::Exact,
    }
}

/// Use this palette from now on.
pub fn set_palette(palette: Palette) {
    let number = match palette {
        Palette::Dark => 0,
        Palette::Light => 1,
        Palette::Neon => 2,
    };
    PALETTE.store(number, Ordering::Relaxed);
}

/// Draw for a terminal that can show this much.
pub fn set_depth(depth: Depth) {
    let number = match depth {
        Depth::Exact => 0,
        Depth::Indexed => 1,
        Depth::Basic => 2,
        Depth::Mono => 3,
    };
    DEPTH.store(number, Ordering::Relaxed);
}

/// The choices of the Appearance setting: what the user sees, and what the file says.
pub const APPEARANCES: [(&str, &str); 4] = [
    ("System", "system"),
    ("Light", "light"),
    ("Dark", "dark"),
    ("Pastel neon", "pastel-neon"),
];

/// The palette for an Appearance setting. Anything unknown follows the system.
#[must_use]
pub fn for_appearance(setting: &str) -> Palette {
    match setting {
        "light" => Palette::Light,
        "dark" => Palette::Dark,
        "pastel-neon" => Palette::Neon,
        _ if system_is_dark() => Palette::Dark,
        _ => Palette::Light,
    }
}

/// Whether the desktop is dark; also if it cannot be asked, like on a server.
fn system_is_dark() -> bool {
    let (program, args): (&str, &[&str]) = match std::env::consts::OS {
        "macos" => ("defaults", &["read", "-g", "AppleInterfaceStyle"]),
        "windows" => (
            "reg",
            &[
                "query",
                r"HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize",
                "/v",
                "AppsUseLightTheme",
            ],
        ),
        _ => (
            "gsettings",
            &["get", "org.gnome.desktop.interface", "color-scheme"],
        ),
    };
    let output = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output();
    output.map_or(true, |output| {
        says_dark(
            std::env::consts::OS,
            output.status.success(),
            &String::from_utf8_lossy(&output.stdout),
        )
    })
}

fn says_dark(os: &str, answered: bool, answer: &str) -> bool {
    match os {
        // The setting only exists while the system is dark.
        "macos" => answered && answer.contains("Dark"),
        "windows" => !(answered && answer.contains("0x1")),
        _ => !(answered && (answer.contains("light") || answer.contains("default"))),
    }
}

/// What this terminal can show, by the variables it sets.
#[must_use]
pub fn detect_depth() -> Depth {
    depth_of(|name| std::env::var_os(name), cfg!(windows))
}

fn depth_of(var: impl Fn(&str) -> Option<std::ffi::OsString>, windows: bool) -> Depth {
    let text = |name: &str| {
        var(name)
            .as_deref()
            .map(OsStr::to_string_lossy)
            .map(|value| value.to_lowercase())
            .unwrap_or_default()
    };
    let term = text("TERM");
    let color = text("COLORTERM");
    if !text("NO_COLOR").is_empty() || term == "dumb" {
        Depth::Mono
    } else if color.contains("truecolor")
        || color.contains("24bit")
        || windows
        || ["kitty", "ghostty", "alacritty", "wezterm", "direct"]
            .iter()
            .any(|known| term.contains(known))
        || ["iterm.app", "wezterm", "ghostty", "vscode"].contains(&text("TERM_PROGRAM").as_str())
    {
        Depth::Exact
    } else if term.contains("256") {
        Depth::Indexed
    } else {
        Depth::Basic
    }
}

macro_rules! colors {
    ($($(#[$about:meta])* $name:ident = $dark:literal / $light:literal / $neon:literal, $basic:ident;)*) => {
        $($(#[$about])*
        #[must_use]
        pub fn $name() -> Color {
            shown([$dark, $light, $neon], Color::$basic)
        })*

        /// Every colour with its values, to compare them with the desktop app's.
        #[cfg(test)]
        const COLORS: &[(&str, [u32; 3])] = &[$((stringify!($name), [$dark, $light, $neon])),*];
    };
}

// The values are the desktop app's (`skie-app/src/theme.rs`); a test compares them. The last
// column is the nearest of a terminal's own 16 colours.
colors! {
    /// Behind everything.
    bg = 0x0014_1417 / 0x00f5_f5f8 / 0x000a_0a0c, Reset;
    /// Behind the list of pages, the status line and the key hints.
    sidebar = 0x000e_0e11 / 0x00ea_eaf0 / 0x0005_0506, Reset;
    /// Behind a panel.
    surface = 0x001b_1b20 / 0x00ff_ffff / 0x0012_1215, Reset;
    /// The outline of a panel.
    border_strong = 0x003a_3a44 / 0x00b4_b4c0 / 0x003a_3a44, DarkGray;
    /// Text.
    text = 0x00e8_e8ec / 0x001b_1b22 / 0x00f4_f4f8, Reset;
    /// Text of less importance.
    text_dim = 0x009b_9ba8 / 0x0058_5866 / 0x00a8_a8b8, Gray;
    /// Text of the least importance.
    text_faint = 0x008d_8d9a / 0x0067_6775 / 0x008a_8a99, DarkGray;
    /// A fill that carries [`on_accent`].
    accent = 0x0070_4aff / 0x0062_46e8 / 0x00b8_a6ff, Cyan;
    /// Skie's own colour, as text.
    accent_text = 0x0092_7aff / 0x0062_46e8 / 0x00b8_a6ff, Cyan;
    /// Text on a fill.
    on_accent = 0x00ff_ffff / 0x00ff_ffff / 0x000a_0a0c, Black;
    /// Running, done.
    green = 0x003f_b950 / 0x001a_7733 / 0x008d_ffcf, Green;
    /// Under way, or worth a look.
    amber = 0x00d2_9922 / 0x008b_5d00 / 0x00ff_f38a, Yellow;
    /// Failed, or about to delete something.
    red = 0x00f8_554d / 0x00c9_222e / 0x00ff_9ecf, Red;
    /// Stopped.
    gray = 0x0087_8f9a / 0x0060_6873 / 0x008a_8a99, DarkGray;
    /// Information, such as names of other things.
    info = 0x0058_a6ff / 0x000a_5bc4 / 0x008a_d8ff, Blue;
    /// A second highlight, such as sizes.
    peach = 0x00f0_883e / 0x00a4_4a00 / 0x00ff_b38a, Magenta;
}

/// The selected row: the panel with a little of the accent in it.
const SELECTED: [u32; 3] = [0x0028_2140, 0x00eb_e7fd, 0x0026_2235];

fn shown(values: [u32; 3], basic: Color) -> Color {
    let [dark, light, neon] = values;
    let value = match palette() {
        Palette::Dark => dark,
        Palette::Light => light,
        Palette::Neon => neon,
    };
    let [_, red, green, blue] = value.to_be_bytes();
    match depth() {
        Depth::Exact => Color::Rgb(red, green, blue),
        Depth::Indexed => Color::Indexed(nearest(red, green, blue)),
        Depth::Basic => basic,
        Depth::Mono => Color::Reset,
    }
}

/// The nearest of xterm's 6×6×6 colours and 24 grays.
fn nearest(red: u8, green: u8, blue: u8) -> u8 {
    const STEPS: [u8; 6] = [0, 95, 135, 175, 215, 255];
    let step = |value: u8| {
        (0_u8..)
            .zip(STEPS)
            .min_by_key(|(_, step)| step.abs_diff(value))
            .unwrap_or_default()
    };
    let distance = |candidate: [u8; 3]| {
        [red, green, blue]
            .into_iter()
            .zip(candidate)
            .map(|(a, b)| u32::from(a.abs_diff(b)).pow(2))
            .sum::<u32>()
    };
    let ((r, red_step), (g, green_step), (b, blue_step)) = (step(red), step(green), step(blue));
    let cube = r
        .saturating_mul(36)
        .saturating_add(g.saturating_mul(6))
        .saturating_add(b)
        .saturating_add(16);
    let gray = (0_u8..24)
        .map(|index| {
            let level = index.saturating_mul(10).saturating_add(8);
            (index.saturating_add(232), distance([level; 3]))
        })
        .min_by_key(|(_, distance)| *distance);
    match gray {
        Some((gray, off)) if off < distance([red_step, green_step, blue_step]) => gray,
        _ => cube,
    }
}

/// Bold text in the accent: headings and names of what is open.
#[must_use]
pub fn heading() -> Style {
    Style::new().fg(accent_text()).add_modifier(Modifier::BOLD)
}

/// Quieter text; without colours, dimmed.
#[must_use]
pub fn quiet() -> Style {
    match depth() {
        Depth::Basic | Depth::Mono => Style::new().add_modifier(Modifier::DIM),
        Depth::Exact | Depth::Indexed => Style::new().fg(text_dim()),
    }
}

/// The selected row or item. Cells keep their own colours where the terminal has enough of them.
#[must_use]
pub fn selected() -> Style {
    match depth() {
        Depth::Basic | Depth::Mono => Style::new().add_modifier(Modifier::REVERSED),
        Depth::Exact | Depth::Indexed => Style::new()
            .bg(shown(SELECTED, Color::Reset))
            .add_modifier(Modifier::BOLD),
    }
}

/// The page that is open, among the others: a filled label.
#[must_use]
pub fn current() -> Style {
    filled(accent())
}

/// A filled label in this colour.
#[must_use]
pub fn filled(color: Color) -> Style {
    let style = Style::new().add_modifier(Modifier::BOLD);
    if depth() == Depth::Mono {
        style.add_modifier(Modifier::REVERSED)
    } else {
        style.fg(on_accent()).bg(color)
    }
}

/// A panel with an outline, like the desktop app's cards.
#[must_use]
pub fn panel() -> Block<'static> {
    outlined(border_strong())
}

/// A panel with an outline in this colour, for something that is asked or chosen.
#[must_use]
pub fn outlined(color: Color) -> Block<'static> {
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(color))
        .title_style(heading())
        .style(Style::new().fg(text()).bg(surface()))
}

/// How a table column with this heading looks where a cell does not say otherwise.
#[must_use]
pub fn column(heading: &str) -> Style {
    let color = match heading {
        "NAME" | "REPOSITORY" | "TASK" | "REGISTRY" | "PROJECT" | "APP" => {
            return Style::new().fg(text()).add_modifier(Modifier::BOLD);
        }
        "IMAGE" | "TAG" | "NAMESPACE" | "USER" | "VERSION" => info(),
        "PORTS" | "DESTINATION" | "SUBNETS" | "SERVER" | "CLUSTER" => accent_text(),
        "SIZE" | "MEMORY" | "DISK" | "CPUS" | "USED BY" | "CONTAINERS" | "SERVICES" => peach(),
        "ID" | "IMAGE ID" | "CREATED" | "STARTED" | "CHANGED" | "AGE" | "MOUNTPOINT" => {
            text_faint()
        }
        "ACTIVE" | "DEFAULT" | "" => green(),
        _ => text_dim(),
    };
    Style::new().fg(color)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The desktop app's file, to compare with.
    const DESKTOP: &str = include_str!("../../skie-app/src/theme.rs");

    fn number(literal: &str) -> u32 {
        let digits = literal.trim().trim_start_matches("0x").replace('_', "");
        u32::from_str_radix(&digits, 16).expect("a colour")
    }

    #[test]
    fn the_colours_are_the_desktop_app_s() {
        for (name, values) in COLORS {
            let line = DESKTOP
                .lines()
                .find_map(|line| line.trim().strip_prefix(&format!("{name} = ")))
                .unwrap_or_else(|| panic!("the desktop app has no colour {name}"));
            let theirs: Vec<u32> = line.trim_end_matches(',').split('/').map(number).collect();
            assert_eq!(theirs, values, "{name}");
        }
    }

    fn luminance(color: u32) -> f64 {
        let [_, red, green, blue] = color.to_be_bytes();
        let channel = |value: u8| {
            let value = f64::from(value) / 255.0;
            if value <= 0.03928 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        };
        0.0722_f64.mul_add(
            channel(blue),
            0.7152_f64.mul_add(channel(green), 0.2126 * channel(red)),
        )
    }

    /// WCAG AA. The desktop app checks its own surfaces; the selected row is only here.
    #[test]
    fn text_is_readable_on_the_selected_row() {
        for (name, values) in COLORS {
            if [
                "bg",
                "sidebar",
                "surface",
                "border_strong",
                "accent",
                "on_accent",
            ]
            .contains(name)
            {
                continue;
            }
            for (text, row) in values.iter().zip(SELECTED) {
                let (text, row) = (luminance(*text), luminance(row));
                let ratio = (text.max(row) + 0.05) / (text.min(row) + 0.05);
                assert!(ratio >= 4.5, "{name} on a selected row: {ratio:.2}:1");
            }
        }
    }

    #[test]
    fn a_256_colour_terminal_gets_the_nearest_colour() {
        assert_eq!(nearest(0, 0, 0), 16);
        assert_eq!(nearest(255, 255, 255), 231);
        assert_eq!(nearest(0xff, 0x00, 0x00), 196);
        assert_eq!(nearest(0x1b, 0x1b, 0x20), 234, "a dark gray, not black");
        assert_eq!(nearest(0x92, 0x7a, 0xff), 105, "violet");
    }

    #[test]
    fn what_a_terminal_can_show_is_read_from_its_variables() {
        let with = |vars: &'static [(&str, &str)]| {
            depth_of(
                move |name| {
                    vars.iter()
                        .find(|(known, _)| *known == name)
                        .map(|(_, value)| (*value).into())
                },
                false,
            )
        };
        assert_eq!(with(&[("COLORTERM", "truecolor")]), Depth::Exact);
        assert_eq!(with(&[("TERM", "xterm-kitty")]), Depth::Exact);
        assert_eq!(with(&[("TERM", "xterm-256color")]), Depth::Indexed);
        assert_eq!(with(&[("TERM", "linux")]), Depth::Basic);
        assert_eq!(
            with(&[("NO_COLOR", "1"), ("COLORTERM", "truecolor")]),
            Depth::Mono
        );
        assert_eq!(with(&[("NO_COLOR", ""), ("TERM", "xterm")]), Depth::Basic);
    }

    #[test]
    fn each_system_says_dark_in_its_own_way() {
        assert!(says_dark("macos", true, "Dark\n"));
        assert!(!says_dark("macos", false, ""), "no such setting: light");
        assert!(says_dark(
            "windows",
            true,
            "AppsUseLightTheme REG_DWORD 0x0"
        ));
        assert!(!says_dark(
            "windows",
            true,
            "AppsUseLightTheme REG_DWORD 0x1"
        ));
        assert!(says_dark("linux", true, "'prefer-dark'"));
        assert!(!says_dark("linux", true, "'default'"));
        assert!(says_dark("linux", false, ""), "nobody to ask");
    }
}
