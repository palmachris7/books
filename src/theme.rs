use ratatui::style::Color;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Theme {
    Dark,
    Light,
}

impl Theme {
    pub fn toggle(&mut self) {
        *self = match self {
            Self::Dark => Self::Light,
            Self::Light => Self::Dark,
        };
    }

    pub const fn is_dark(self) -> bool {
        matches!(self, Self::Dark)
    }

    pub const fn from_dark(dark: bool) -> Self {
        if dark { Self::Dark } else { Self::Light }
    }
}

pub const fn rgb(c: (u8, u8, u8)) -> Color {
    Color::Rgb(c.0, c.1, c.2)
}

#[derive(Clone, Copy, Debug)]
pub struct Palette {
    pub bg: (u8, u8, u8),
    pub surface: (u8, u8, u8),
    pub bar_bg: (u8, u8, u8),
    pub bar_fg: (u8, u8, u8),
    pub fg: (u8, u8, u8),
    pub muted: (u8, u8, u8),
    pub border: (u8, u8, u8),
    pub accent: (u8, u8, u8),
    pub accent_alt: (u8, u8, u8),
    pub sel_bg: (u8, u8, u8),
    pub sel_fg: (u8, u8, u8),
    pub sel_border: (u8, u8, u8),
    pub code_fg: (u8, u8, u8),
    pub orp: (u8, u8, u8),
    pub guide: (u8, u8, u8),
    pub hint_bg: (u8, u8, u8),
    pub hint_fg: (u8, u8, u8),
    pub popup_bg: (u8, u8, u8),
    pub popup_fg: (u8, u8, u8),
    pub popup_border: (u8, u8, u8),
    pub search_bg: (u8, u8, u8),
    pub search_fg: (u8, u8, u8),
    pub search_active_bg: (u8, u8, u8),
    pub search_active_fg: (u8, u8, u8),
    pub error: (u8, u8, u8),
}

impl Palette {
    /// Calm Nord Dark palette.
    pub const fn dark() -> Self {
        Self {
            bg: (46, 52, 64),
            surface: (59, 66, 82),
            bar_bg: (40, 45, 56),
            bar_fg: (236, 239, 244),
            fg: (236, 239, 244),
            muted: (136, 148, 170),
            border: (76, 86, 106),
            accent: (136, 192, 208),
            accent_alt: (129, 161, 193),
            sel_bg: (67, 76, 94),
            sel_fg: (236, 239, 244),
            sel_border: (235, 203, 139),
            code_fg: (163, 190, 140),
            orp: (255, 90, 95),
            guide: (136, 192, 208),
            hint_bg: (235, 203, 139),
            hint_fg: (30, 34, 42),
            popup_bg: (52, 59, 73),
            popup_fg: (236, 239, 244),
            popup_border: (129, 161, 193),
            search_bg: (235, 203, 139),
            search_fg: (30, 34, 42),
            search_active_bg: (208, 135, 112),
            search_active_fg: (24, 28, 34),
            error: (191, 97, 106),
        }
    }

    /// Warm Paper Light palette.
    pub const fn light() -> Self {
        Self {
            bg: (250, 248, 244),
            surface: (240, 236, 229),
            bar_bg: (233, 229, 221),
            bar_fg: (36, 41, 47),
            fg: (36, 41, 47),
            muted: (110, 119, 129),
            border: (205, 199, 189),
            accent: (29, 106, 117),
            accent_alt: (60, 110, 150),
            sel_bg: (220, 234, 242),
            sel_fg: (24, 29, 36),
            sel_border: (29, 106, 117),
            code_fg: (128, 60, 20),
            orp: (217, 56, 30),
            guide: (29, 106, 117),
            hint_bg: (250, 204, 21),
            hint_fg: (20, 20, 20),
            popup_bg: (252, 250, 247),
            popup_fg: (36, 41, 47),
            popup_border: (130, 145, 165),
            search_bg: (250, 225, 140),
            search_fg: (24, 29, 36),
            search_active_bg: (217, 119, 87),
            search_active_fg: (255, 255, 255),
            error: (190, 45, 45),
        }
    }

    pub const fn for_theme(theme: Theme) -> Self {
        match theme {
            Theme::Dark => Self::dark(),
            Theme::Light => Self::light(),
        }
    }

    pub const fn for_dark(dark_mode: bool) -> Self {
        if dark_mode {
            Self::dark()
        } else {
            Self::light()
        }
    }
}
