//! Color themes for the terminal view.

use clap::ValueEnum;
use ratatui::style::Color;

/// A color theme, chosen with `--theme`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Theme {
    /// Silver and gray.
    Zinc,
    /// Rust orange.
    Rust,
}

/// The colors one theme uses.
#[derive(Debug, Clone, Copy)]
pub struct Palette {
    pub title: Color,
    pub border: Color,
    pub text: Color,
    pub selected_bg: Color,
    pub warning: Color,
}

impl Theme {
    /// The colors for this theme.
    pub fn palette(self) -> Palette {
        match self {
            Theme::Zinc => Palette {
                title: Color::Rgb(192, 192, 192),
                border: Color::Rgb(50, 50, 50),
                text: Color::Rgb(220, 220, 220),
                selected_bg: Color::Rgb(100, 100, 100),
                warning: Color::Red,
            },
            Theme::Rust => Palette {
                title: Color::Rgb(183, 65, 14),
                border: Color::Rgb(139, 69, 19),
                text: Color::Rgb(255, 160, 122),
                selected_bg: Color::Rgb(205, 92, 92),
                warning: Color::Red,
            },
        }
    }
}
