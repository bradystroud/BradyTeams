use std::cell::Cell;
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Shade {
    #[default]
    Dark,
    Light,
    HighContrast,
}

impl Shade {
    pub const ALL: [Shade; 3] = [Shade::Dark, Shade::Light, Shade::HighContrast];

    pub fn is_dark(self) -> bool {
        !matches!(self, Shade::Light)
    }

    fn index(self) -> u8 {
        match self {
            Shade::Dark => 0,
            Shade::Light => 1,
            Shade::HighContrast => 2,
        }
    }

    fn from_index(index: u8) -> Shade {
        match index {
            1 => Shade::Light,
            2 => Shade::HighContrast,
            _ => Shade::Dark,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Palette {
    pub shade: Shade,
    pub background: u32,
    pub surface: u32,
    pub surface_raised: u32,
    pub row_hover: u32,
    pub popup: u32,
    pub popup_hover: u32,
    pub popup_nested: u32,
    pub popup_nested_hover: u32,
    pub reply_surface: u32,
    pub border: u32,
    pub border_strong: u32,
    pub foreground: u32,
    pub text_strong: u32,
    pub text_soft: u32,
    pub text_muted: u32,
    pub text_faint: u32,
    pub accent: u32,
    pub accent_text: u32,
    pub accent_soft: u32,
    pub accent_strong: u32,
    pub on_accent: u32,
    pub bubble_own: u32,
    pub bubble_other: u32,
    pub reaction_on_own: u32,
    pub mention_background: u32,
    pub mention_background_own: u32,
    pub own_meta: u32,
    pub own_read: u32,
    pub drop_background: u32,
    pub selection: u32,
    pub rule_own: u32,
    pub badge_muted: u32,
    pub toast_mention: u32,
    pub green: u32,
    pub red: u32,
    pub red_soft: u32,
    pub red_tint: u32,
    pub amber: u32,
    pub out_of_office: u32,
    pub close_button_hover: u32,
    pub close_button_pressed: u32,
    pub meeting_avatar: u32,
    pub bot_avatar: u32,
    pub avatar_palette: [u32; 6],
    pub code_surface: u32,
    pub code_header_border: u32,
    pub inline_code_fill: u32,
    pub inline_code_fill_own: u32,
    pub quote_fill: u32,
    pub inline_code_border: u32,
    pub code_frame: u32,
    pub table_header: u32,
}

#[derive(Debug, PartialEq, Eq)]
pub struct ColorScheme {
    pub id: &'static str,
    pub name: &'static str,
    /// A brand mark the title bar shows beside the app name, so a window in this scheme is easy
    /// to tell apart from a window of another profile.
    pub logo: Option<SchemeLogo>,
    pub dark: Palette,
    pub light: Palette,
}

/// Asset paths of one logo, for dark and for light grounds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SchemeLogo {
    pub dark: &'static str,
    pub light: &'static str,
    /// Width and height of the SVG view box. Both variants share it.
    pub size: (u16, u16),
}

impl SchemeLogo {
    pub fn width_over_height(self) -> f32 {
        f32::from(self.size.0) / f32::from(self.size.1)
    }

    pub fn for_shade(self, shade: Shade) -> &'static str {
        if shade.is_dark() {
            self.dark
        } else {
            self.light
        }
    }
}

impl ColorScheme {
    pub fn palette(&self, shade: Shade) -> &Palette {
        match shade {
            Shade::Dark => &self.dark,
            Shade::Light => &self.light,
            Shade::HighContrast => &HIGH_CONTRAST,
        }
    }
}

const AVATAR_PALETTE: [u32; 6] = [0x9a4a22, 0x44606e, 0x8a3434, 0x4f6a3c, 0x6a4f7a, 0x2f6b63];

const DARK_BASE: Palette = Palette {
    shade: Shade::Dark,
    background: 0,
    surface: 0,
    surface_raised: 0,
    row_hover: 0,
    popup: 0,
    popup_hover: 0,
    popup_nested: 0,
    popup_nested_hover: 0,
    reply_surface: 0,
    border: 0,
    border_strong: 0,
    foreground: 0,
    text_strong: 0,
    text_soft: 0,
    text_muted: 0,
    text_faint: 0,
    accent: 0,
    accent_text: 0,
    accent_soft: 0,
    accent_strong: 0,
    on_accent: 0,
    bubble_own: 0,
    bubble_other: 0,
    reaction_on_own: 0,
    mention_background: 0,
    mention_background_own: 0,
    own_meta: 0,
    own_read: 0,
    drop_background: 0,
    selection: 0,
    rule_own: 0,
    badge_muted: 0,
    toast_mention: 0,
    green: 0,
    red: 0,
    red_soft: 0,
    red_tint: 0,
    amber: 0,
    out_of_office: 0xc239b3,
    close_button_hover: 0,
    close_button_pressed: 0,
    meeting_avatar: 0x4f52b2,
    bot_avatar: 0x3a96dd,
    avatar_palette: AVATAR_PALETTE,
    code_surface: 0x0000003d,
    code_header_border: 0xffffff0f,
    inline_code_fill: 0xffffff14,
    inline_code_fill_own: 0x0000003d,
    quote_fill: 0x00000052,
    inline_code_border: 0xffffff1a,
    code_frame: 0xffffff3d,
    table_header: 0xffffff0d,
};

const LIGHT_BASE: Palette = Palette {
    shade: Shade::Light,
    code_surface: 0x0000000a,
    code_header_border: 0x0000000f,
    inline_code_fill: 0x0000000d,
    inline_code_fill_own: 0x0000000f,
    quote_fill: 0x0000000a,
    inline_code_border: 0x00000014,
    code_frame: 0x0000002e,
    table_header: 0x00000008,
    ..DARK_BASE
};

pub const BRADY_TEAMS: ColorScheme = ColorScheme {
    id: "bradyteams",
    name: "BradyTeams",
    logo: None,
    dark: Palette {
        background: 0x12141a,
        surface: 0x181a20,
        surface_raised: 0x24262c,
        row_hover: 0x1d2026,
        popup: 0x2c2e35,
        popup_hover: 0x373941,
        popup_nested: 0x383a43,
        popup_nested_hover: 0x444650,
        reply_surface: 0x1b1d23,
        border: 0x26282f,
        border_strong: 0x3d3f46,
        foreground: 0xe0e2e8,
        text_strong: 0xd1d4db,
        text_soft: 0xc3c5ce,
        text_muted: 0x9597a0,
        text_faint: 0x84868f,
        accent: 0x4c8dff,
        accent_text: 0x7aaaff,
        accent_soft: 0xb9d1ff,
        accent_strong: 0x2f5fd0,
        on_accent: 0x12141a,
        bubble_own: 0x1b2a51,
        bubble_other: 0x24262c,
        reaction_on_own: 0x1f366c,
        mention_background: 0x1b273f,
        mention_background_own: 0x172038,
        own_meta: 0xa2abc1,
        own_read: 0xb9d1ff,
        drop_background: 0x4c8dff14,
        selection: 0x4c8dff66,
        rule_own: 0x203a75,
        badge_muted: 0x3d3f46,
        toast_mention: 0x192335,
        green: 0x22c55e,
        red: 0xef4444,
        red_soft: 0xf87171,
        red_tint: 0xfca5a5,
        amber: 0xfbbf24,
        close_button_hover: 0xc42b1c,
        close_button_pressed: 0xb5271a,
        ..DARK_BASE
    },
    light: Palette {
        background: 0xe2e3e9,
        surface: 0xeceef2,
        surface_raised: 0xffffff,
        row_hover: 0xf2f4f7,
        popup: 0xffffff,
        popup_hover: 0xe9ebef,
        popup_nested: 0xffffff,
        popup_nested_hover: 0xe4e5eb,
        reply_surface: 0xf1f3f7,
        border: 0xdbdde3,
        border_strong: 0xcaccd3,
        foreground: 0x1b1d23,
        text_strong: 0x2a2b32,
        text_soft: 0x40424c,
        text_muted: 0x5f606a,
        text_faint: 0x6d6e7a,
        accent: 0x2f6bea,
        accent_text: 0x255ed6,
        accent_soft: 0x1f4fb4,
        accent_strong: 0x1d4aa8,
        on_accent: 0xffffff,
        bubble_own: 0xe6edfc,
        bubble_other: 0xffffff,
        reaction_on_own: 0xd1defa,
        mention_background: 0xeef3fd,
        mention_background_own: 0xd1defa,
        own_meta: 0x4b597d,
        own_read: 0x255ed6,
        drop_background: 0x2f6bea14,
        selection: 0x2f6bea40,
        rule_own: 0xc5d6f9,
        badge_muted: 0xcaccd3,
        toast_mention: 0xeef3fd,
        green: 0x16a34a,
        red: 0xc81e1e,
        red_soft: 0xb91c1c,
        red_tint: 0x991b1b,
        amber: 0xc27c0e,
        close_button_hover: 0xc42b1c,
        close_button_pressed: 0xb5271a,
        ..LIGHT_BASE
    },
};

pub const OCEAN: ColorScheme = ColorScheme {
    id: "ocean",
    name: "Ocean",
    logo: None,
    dark: Palette {
        background: 0x111619,
        surface: 0x181c1f,
        surface_raised: 0x23282c,
        row_hover: 0x1d2225,
        popup: 0x2c3035,
        popup_hover: 0x363b40,
        popup_nested: 0x383d42,
        popup_nested_hover: 0x44494f,
        reply_surface: 0x1a1f23,
        border: 0x262b2e,
        border_strong: 0x3d4146,
        foreground: 0xe0e4e7,
        text_strong: 0xd1d6da,
        text_soft: 0xc3c8cd,
        text_muted: 0x959aa0,
        text_faint: 0x84888f,
        accent: 0x22b8cf,
        accent_text: 0x5cd0e2,
        accent_soft: 0xa8e8f2,
        accent_strong: 0x157d93,
        on_accent: 0x111619,
        bubble_own: 0x12353e,
        bubble_other: 0x23282c,
        reaction_on_own: 0x134450,
        mention_background: 0x143036,
        mention_background_own: 0x12272d,
        own_meta: 0x9cb5bd,
        own_read: 0xa8e8f2,
        drop_background: 0x22b8cf14,
        selection: 0x22b8cf66,
        rule_own: 0x134a56,
        badge_muted: 0x3d4146,
        toast_mention: 0x13292f,
        green: 0x22c55e,
        red: 0xef4444,
        red_soft: 0xf87171,
        red_tint: 0xfca5a5,
        amber: 0xfbbf24,
        close_button_hover: 0xc42b1c,
        close_button_pressed: 0xb5271a,
        ..DARK_BASE
    },
    light: Palette {
        background: 0xe2e6e9,
        surface: 0xecf0f2,
        surface_raised: 0xffffff,
        row_hover: 0xf2f6f7,
        popup: 0xffffff,
        popup_hover: 0xe9edef,
        popup_nested: 0xffffff,
        popup_nested_hover: 0xe4e8eb,
        reply_surface: 0xf1f5f7,
        border: 0xdbdfe3,
        border_strong: 0xcaced3,
        foreground: 0x1b1f23,
        text_strong: 0x2a2d32,
        text_soft: 0x40444c,
        text_muted: 0x5f636a,
        text_faint: 0x6d717a,
        accent: 0x0e7c93,
        accent_text: 0x0b6e83,
        accent_soft: 0x0a5f71,
        accent_strong: 0x095566,
        on_accent: 0xffffff,
        bubble_own: 0xe2eff2,
        bubble_other: 0xffffff,
        reaction_on_own: 0xcae2e7,
        mention_background: 0xebf4f6,
        mention_background_own: 0xcae2e7,
        own_meta: 0x455f69,
        own_read: 0x0b6e83,
        drop_background: 0x0e7c9314,
        selection: 0x0e7c9340,
        rule_own: 0xbcdae1,
        badge_muted: 0xcaced3,
        toast_mention: 0xebf4f6,
        green: 0x16a34a,
        red: 0xc81e1e,
        red_soft: 0xb91c1c,
        red_tint: 0x991b1b,
        amber: 0xc27c0e,
        close_button_hover: 0xc42b1c,
        close_button_pressed: 0xb5271a,
        ..LIGHT_BASE
    },
};

pub const FOREST: ColorScheme = ColorScheme {
    id: "forest",
    name: "Forest",
    logo: None,
    dark: Palette {
        background: 0x121615,
        surface: 0x181c1b,
        surface_raised: 0x242828,
        row_hover: 0x1e2221,
        popup: 0x2c3031,
        popup_hover: 0x373b3c,
        popup_nested: 0x393c3e,
        popup_nested_hover: 0x44484b,
        reply_surface: 0x1b1f1f,
        border: 0x272a2a,
        border_strong: 0x3d4142,
        foreground: 0xe0e4e3,
        text_strong: 0xd2d6d6,
        text_soft: 0xc3c7c9,
        text_muted: 0x95999c,
        text_faint: 0x84888b,
        accent: 0x34c77b,
        accent_text: 0x6bdba0,
        accent_soft: 0xb4eecf,
        accent_strong: 0x1f8a52,
        on_accent: 0x121615,
        bubble_own: 0x163927,
        bubble_other: 0x242828,
        reaction_on_own: 0x184a30,
        mention_background: 0x173225,
        mention_background_own: 0x14291f,
        own_meta: 0xa0b7ae,
        own_read: 0xb4eecf,
        drop_background: 0x34c77b14,
        selection: 0x34c77b66,
        rule_own: 0x185034,
        badge_muted: 0x3d4142,
        toast_mention: 0x162b21,
        green: 0x22c55e,
        red: 0xef4444,
        red_soft: 0xf87171,
        red_tint: 0xfca5a5,
        amber: 0xfbbf24,
        close_button_hover: 0xc42b1c,
        close_button_pressed: 0xb5271a,
        ..DARK_BASE
    },
    light: Palette {
        background: 0xe3e6e6,
        surface: 0xedf1f0,
        surface_raised: 0xffffff,
        row_hover: 0xf3f6f4,
        popup: 0xffffff,
        popup_hover: 0xeaeeed,
        popup_nested: 0xffffff,
        popup_nested_hover: 0xe5e8e8,
        reply_surface: 0xf2f5f4,
        border: 0xdcdfe1,
        border_strong: 0xcbced0,
        foreground: 0x1c2021,
        text_strong: 0x2a2e2f,
        text_soft: 0x41454a,
        text_muted: 0x606368,
        text_faint: 0x6e7177,
        accent: 0x1a7f4b,
        accent_text: 0x167244,
        accent_soft: 0x13623a,
        accent_strong: 0x115733,
        on_accent: 0xffffff,
        bubble_own: 0xe4f0e9,
        bubble_other: 0xffffff,
        reaction_on_own: 0xcde3d7,
        mention_background: 0xecf4f0,
        mention_background_own: 0xcde3d7,
        own_meta: 0x485f58,
        own_read: 0x167244,
        drop_background: 0x1a7f4b14,
        selection: 0x1a7f4b40,
        rule_own: 0xbfdbcd,
        badge_muted: 0xcbced0,
        toast_mention: 0xecf4f0,
        green: 0x16a34a,
        red: 0xc81e1e,
        red_soft: 0xb91c1c,
        red_tint: 0x991b1b,
        amber: 0xc27c0e,
        close_button_hover: 0xc42b1c,
        close_button_pressed: 0xb5271a,
        ..LIGHT_BASE
    },
};

pub const PLUM: ColorScheme = ColorScheme {
    id: "plum",
    name: "Plum",
    logo: None,
    dark: Palette {
        background: 0x161218,
        surface: 0x1c191e,
        surface_raised: 0x28242b,
        row_hover: 0x211e24,
        popup: 0x302d34,
        popup_hover: 0x3b373f,
        popup_nested: 0x3c3941,
        popup_nested_hover: 0x48454e,
        reply_surface: 0x1f1c22,
        border: 0x2a272d,
        border_strong: 0x413e45,
        foreground: 0xe4e1e6,
        text_strong: 0xd5d2d9,
        text_soft: 0xc7c4cc,
        text_muted: 0x99969f,
        text_faint: 0x88858e,
        accent: 0xb57cf2,
        accent_text: 0xc9a0f6,
        accent_soft: 0xe5d1fb,
        accent_strong: 0x7d45c4,
        on_accent: 0x161218,
        bubble_own: 0x35214c,
        bubble_other: 0x28242b,
        reaction_on_own: 0x442965,
        mention_background: 0x2f233b,
        mention_background_own: 0x271a34,
        own_meta: 0xb4abbf,
        own_read: 0xe5d1fb,
        drop_background: 0xb57cf214,
        selection: 0xb57cf266,
        rule_own: 0x4a2c6e,
        badge_muted: 0x413e45,
        toast_mention: 0x291f32,
        green: 0x22c55e,
        red: 0xef4444,
        red_soft: 0xf87171,
        red_tint: 0xfca5a5,
        amber: 0xfbbf24,
        close_button_hover: 0xc42b1c,
        close_button_pressed: 0xb5271a,
        ..DARK_BASE
    },
    light: Palette {
        background: 0xe5e3e8,
        surface: 0xf0edf2,
        surface_raised: 0xffffff,
        row_hover: 0xf5f3f6,
        popup: 0xffffff,
        popup_hover: 0xedeaef,
        popup_nested: 0xffffff,
        popup_nested_hover: 0xe7e5ea,
        reply_surface: 0xf4f2f6,
        border: 0xdfdce2,
        border_strong: 0xcdcbd2,
        foreground: 0x1f1c22,
        text_strong: 0x2d2a31,
        text_soft: 0x44414b,
        text_muted: 0x62606a,
        text_faint: 0x706e79,
        accent: 0x8443d1,
        accent_text: 0x7639bf,
        accent_soft: 0x6631a6,
        accent_strong: 0x5a2b94,
        on_accent: 0xffffff,
        bubble_own: 0xf0e8f9,
        bubble_other: 0xffffff,
        reaction_on_own: 0xe4d6f5,
        mention_background: 0xf5effb,
        mention_background_own: 0xe4d6f5,
        own_meta: 0x605077,
        own_read: 0x7639bf,
        drop_background: 0x8443d114,
        selection: 0x8443d140,
        rule_own: 0xddcaf2,
        badge_muted: 0xcdcbd2,
        toast_mention: 0xf5effb,
        green: 0x16a34a,
        red: 0xc81e1e,
        red_soft: 0xb91c1c,
        red_tint: 0x991b1b,
        amber: 0xc27c0e,
        close_button_hover: 0xc42b1c,
        close_button_pressed: 0xb5271a,
        ..LIGHT_BASE
    },
};

pub const GRAPHITE: ColorScheme = ColorScheme {
    id: "graphite",
    name: "Graphite",
    logo: None,
    dark: Palette {
        background: 0x0f0f10,
        surface: 0x161617,
        surface_raised: 0x232325,
        row_hover: 0x1c1c1e,
        popup: 0x2c2c2f,
        popup_hover: 0x38383c,
        popup_nested: 0x3a3a3e,
        popup_nested_hover: 0x47474c,
        reply_surface: 0x19191b,
        border: 0x262628,
        border_strong: 0x3f3f42,
        foreground: 0xf4f4f5,
        text_strong: 0xe4e4e7,
        text_soft: 0xd4d4d8,
        text_muted: 0xa1a1a6,
        text_faint: 0x8e8e93,
        accent: 0xc8ccd4,
        accent_text: 0xd6d9df,
        accent_soft: 0xeceef1,
        accent_strong: 0x6b7280,
        on_accent: 0x0f0f10,
        bubble_own: 0x2b2d32,
        bubble_other: 0x232325,
        reaction_on_own: 0x383c42,
        mention_background: 0x2d2d2f,
        mention_background_own: 0x1e1f22,
        own_meta: 0xbbbcc0,
        own_read: 0xeceef1,
        drop_background: 0xc8ccd414,
        selection: 0xc8ccd466,
        rule_own: 0x3d4048,
        badge_muted: 0x3f3f42,
        toast_mention: 0x252628,
        green: 0x22c55e,
        red: 0xef4444,
        red_soft: 0xf87171,
        red_tint: 0xfca5a5,
        amber: 0xfbbf24,
        close_button_hover: 0xc42b1c,
        close_button_pressed: 0xb5271a,
        ..DARK_BASE
    },
    light: Palette {
        background: 0xe9e9eb,
        surface: 0xf4f4f5,
        surface_raised: 0xffffff,
        row_hover: 0xfafafa,
        popup: 0xffffff,
        popup_hover: 0xf1f1f2,
        popup_nested: 0xffffff,
        popup_nested_hover: 0xebebed,
        reply_surface: 0xf9f9fa,
        border: 0xe2e2e5,
        border_strong: 0xd0d0d4,
        foreground: 0x18181b,
        text_strong: 0x27272a,
        text_soft: 0x3f3f46,
        text_muted: 0x5f5f66,
        text_faint: 0x6e6e76,
        accent: 0x3f4652,
        accent_text: 0x3f4652,
        accent_soft: 0x2f343d,
        accent_strong: 0x262a31,
        on_accent: 0xffffff,
        bubble_own: 0xe8e9ea,
        bubble_other: 0xffffff,
        reaction_on_own: 0xd5d6d9,
        mention_background: 0xefeff0,
        mention_background_own: 0xd5d6d9,
        own_meta: 0x4e4f56,
        own_read: 0x3f4652,
        drop_background: 0x3f465214,
        selection: 0x3f465240,
        rule_own: 0xc9cbcf,
        badge_muted: 0xd0d0d4,
        toast_mention: 0xefeff0,
        green: 0x16a34a,
        red: 0xc81e1e,
        red_soft: 0xb91c1c,
        red_tint: 0x991b1b,
        amber: 0xc27c0e,
        close_button_hover: 0xc42b1c,
        close_button_pressed: 0xb5271a,
        ..LIGHT_BASE
    },
};

pub const RUSTY_TEAMS: ColorScheme = ColorScheme {
    id: "rusty-teams",
    name: "Ember",
    logo: None,
    dark: Palette {
        background: 0x0f0f10,
        surface: 0x161617,
        surface_raised: 0x232325,
        row_hover: 0x1c1c1e,
        popup: 0x2c2c2f,
        popup_hover: 0x38383c,
        popup_nested: 0x3a3a3e,
        popup_nested_hover: 0x47474c,
        reply_surface: 0x19191b,
        border: 0x262628,
        border_strong: 0x3f3f42,
        foreground: 0xf4f4f5,
        text_strong: 0xe4e4e7,
        text_soft: 0xd4d4d8,
        text_muted: 0xa1a1a6,
        text_faint: 0x8e8e93,
        accent: 0xce6a3b,
        accent_text: 0xe08a5c,
        accent_soft: 0xf5c4a5,
        accent_strong: 0xa84f27,
        on_accent: 0x0f0f10,
        bubble_own: 0x4f2a1b,
        bubble_other: 0x232325,
        reaction_on_own: 0x6b3a26,
        mention_background: 0x3a2a23,
        mention_background_own: 0x3b1d11,
        own_meta: 0xc9a28c,
        own_read: 0xf5c4a5,
        drop_background: 0xce6a3b14,
        selection: 0xce6a3b66,
        rule_own: 0x6a3a25,
        badge_muted: 0x3f3f42,
        toast_mention: 0x2e1d15,
        green: 0x22c55e,
        red: 0xef4444,
        red_soft: 0xf87171,
        red_tint: 0xfca5a5,
        amber: 0xfbbf24,
        close_button_hover: 0xc42b1c,
        close_button_pressed: 0xb5271a,
        ..DARK_BASE
    },
    light: Palette {
        background: 0xe9e9eb,
        surface: 0xf4f4f5,
        surface_raised: 0xffffff,
        row_hover: 0xfafafa,
        popup: 0xffffff,
        popup_hover: 0xf1f1f2,
        popup_nested: 0xffffff,
        popup_nested_hover: 0xebebed,
        reply_surface: 0xf9f9fa,
        border: 0xe2e2e5,
        border_strong: 0xd0d0d4,
        foreground: 0x18181b,
        text_strong: 0x27272a,
        text_soft: 0x3f3f46,
        text_muted: 0x5f5f66,
        text_faint: 0x6e6e76,
        accent: 0xb4501f,
        accent_text: 0xa84a1d,
        accent_soft: 0x8f3d17,
        accent_strong: 0x93421d,
        on_accent: 0xffffff,
        bubble_own: 0xfae6da,
        bubble_other: 0xffffff,
        reaction_on_own: 0xf2cfb9,
        mention_background: 0xfbebe1,
        mention_background_own: 0xf2cfb9,
        own_meta: 0x7a5444,
        own_read: 0xa84a1d,
        drop_background: 0xb4501f14,
        selection: 0xb4501f40,
        rule_own: 0xecc3a8,
        badge_muted: 0xd0d0d4,
        toast_mention: 0xfbebe1,
        green: 0x16a34a,
        red: 0xc81e1e,
        red_soft: 0xb91c1c,
        red_tint: 0x991b1b,
        amber: 0xc27c0e,
        close_button_hover: 0xc42b1c,
        close_button_pressed: 0xb5271a,
        ..LIGHT_BASE
    },
};

pub const TEAMS: ColorScheme = ColorScheme {
    id: "teams",
    name: "Teams",
    logo: None,
    dark: Palette {
        background: 0x0a0a0a,
        surface: 0x1f1f1f,
        surface_raised: 0x2e2e2e,
        row_hover: 0x292929,
        popup: 0x333333,
        popup_hover: 0x3d3d3d,
        popup_nested: 0x424242,
        popup_nested_hover: 0x4d4d4d,
        reply_surface: 0x242424,
        border: 0x333333,
        border_strong: 0x3d3d3d,
        foreground: 0xffffff,
        text_strong: 0xe0e0e0,
        text_soft: 0xd6d6d6,
        text_muted: 0xadadad,
        text_faint: 0x999999,
        accent: 0x5b5fc7,
        accent_text: 0x7f85f5,
        accent_soft: 0xaab1fa,
        accent_strong: 0x444791,
        on_accent: 0xffffff,
        bubble_own: 0x2f2f4a,
        bubble_other: 0x292929,
        reaction_on_own: 0x383966,
        mention_background: 0x2f2f4a,
        mention_background_own: 0x3d3e78,
        own_meta: 0xadadad,
        own_read: 0xaab1fa,
        drop_background: 0x5b5fc714,
        selection: 0x5b5fc766,
        rule_own: 0x444791,
        badge_muted: 0x3d3d3d,
        toast_mention: 0x2f2f4a,
        green: 0x92c353,
        red: 0xc4314b,
        red_soft: 0xe37d80,
        red_tint: 0xf1bbbc,
        amber: 0xffaa44,
        close_button_hover: 0xc4314b,
        close_button_pressed: 0xa72037,
        ..DARK_BASE
    },
    light: Palette {
        background: 0xebebeb,
        surface: 0xf5f5f5,
        surface_raised: 0xffffff,
        row_hover: 0xfafafa,
        popup: 0xffffff,
        popup_hover: 0xf5f5f5,
        popup_nested: 0xffffff,
        popup_nested_hover: 0xf0f0f0,
        reply_surface: 0xfafafa,
        border: 0xe0e0e0,
        border_strong: 0xd1d1d1,
        foreground: 0x242424,
        text_strong: 0x333333,
        text_soft: 0x424242,
        text_muted: 0x616161,
        text_faint: 0x707070,
        accent: 0x5b5fc7,
        accent_text: 0x5b5fc7,
        accent_soft: 0x4f52b2,
        accent_strong: 0x444791,
        on_accent: 0xffffff,
        bubble_own: 0xe8ebfa,
        bubble_other: 0xffffff,
        reaction_on_own: 0xdce0fa,
        mention_background: 0xe8ebfa,
        mention_background_own: 0xc5cbfa,
        own_meta: 0x616161,
        own_read: 0x4f52b2,
        drop_background: 0x5b5fc714,
        selection: 0x5b5fc740,
        rule_own: 0xc5cbfa,
        badge_muted: 0xd1d1d1,
        toast_mention: 0xe8ebfa,
        green: 0x13a10e,
        red: 0xc4314b,
        red_soft: 0xb10e1c,
        red_tint: 0x8e192e,
        amber: 0xc27c0e,
        close_button_hover: 0xc4314b,
        close_button_pressed: 0xa72037,
        ..LIGHT_BASE
    },
};

pub const SSW: ColorScheme = ColorScheme {
    id: "ssw",
    name: "SSW",
    logo: Some(SchemeLogo {
        dark: "symbols/ssw_logo_dark.svg",
        light: "symbols/ssw_logo_light.svg",
        size: (90, 60),
    }),
    dark: Palette {
        background: 0x111111,
        surface: 0x171717,
        surface_raised: 0x262626,
        row_hover: 0x1f1f1f,
        popup: 0x2e2e2e,
        popup_hover: 0x3a3a3a,
        popup_nested: 0x3c3c3c,
        popup_nested_hover: 0x494949,
        reply_surface: 0x1b1b1b,
        border: 0x2a2a2a,
        border_strong: 0x444444,
        foreground: 0xf5f5f5,
        text_strong: 0xe5e5e5,
        text_soft: 0xd6d6d6,
        text_muted: 0xaaaaaa,
        text_faint: 0x8f8f8f,
        accent: 0xcc4141,
        accent_text: 0xeb6b6b,
        accent_soft: 0xf5b5b5,
        accent_strong: 0xa83232,
        on_accent: 0xffffff,
        bubble_own: 0x4a1f1f,
        bubble_other: 0x262626,
        reaction_on_own: 0x6b2c2c,
        mention_background: 0x3a2424,
        mention_background_own: 0x3d1515,
        own_meta: 0xd9a8a8,
        own_read: 0xf5b5b5,
        drop_background: 0xcc414114,
        selection: 0xcc414166,
        rule_own: 0x6e2b2b,
        badge_muted: 0x444444,
        toast_mention: 0x2e1818,
        green: 0x22c55e,
        red: 0xef4444,
        red_soft: 0xf87171,
        red_tint: 0xfca5a5,
        amber: 0xfbbf24,
        close_button_hover: 0xc42b1c,
        close_button_pressed: 0xb5271a,
        ..DARK_BASE
    },
    light: Palette {
        background: 0xebebeb,
        surface: 0xf5f5f5,
        surface_raised: 0xffffff,
        row_hover: 0xfafafa,
        popup: 0xffffff,
        popup_hover: 0xf2f2f2,
        popup_nested: 0xffffff,
        popup_nested_hover: 0xececec,
        reply_surface: 0xfafafa,
        border: 0xe3e3e3,
        border_strong: 0xd1d1d1,
        foreground: 0x1a1a1a,
        text_strong: 0x262626,
        text_soft: 0x333333,
        text_muted: 0x5e5e5e,
        text_faint: 0x707070,
        accent: 0xcc4141,
        accent_text: 0xb33636,
        accent_soft: 0x8f2a2a,
        accent_strong: 0xa83232,
        on_accent: 0xffffff,
        bubble_own: 0xfbe3e3,
        bubble_other: 0xffffff,
        reaction_on_own: 0xf2c4c4,
        mention_background: 0xfcebeb,
        mention_background_own: 0xf2c4c4,
        own_meta: 0x7a4444,
        own_read: 0xb33636,
        drop_background: 0xcc414114,
        selection: 0xcc414140,
        rule_own: 0xedbdbd,
        badge_muted: 0xd1d1d1,
        toast_mention: 0xfcebeb,
        green: 0x16a34a,
        red: 0xc81e1e,
        red_soft: 0xb91c1c,
        red_tint: 0x991b1b,
        amber: 0xc27c0e,
        close_button_hover: 0xc42b1c,
        close_button_pressed: 0xb5271a,
        ..LIGHT_BASE
    },
};

pub const ASF: ColorScheme = ColorScheme {
    id: "asf",
    name: "ASF",
    logo: Some(SchemeLogo {
        dark: "symbols/asf_logo_dark.svg",
        light: "symbols/asf_logo_light.svg",
        size: (540, 245),
    }),
    dark: Palette {
        background: 0x05152b,
        surface: 0x081d38,
        surface_raised: 0x112c50,
        row_hover: 0x0d2648,
        popup: 0x14315a,
        popup_hover: 0x1a3a66,
        popup_nested: 0x1b3c69,
        popup_nested_hover: 0x224576,
        reply_surface: 0x0a2140,
        border: 0x15304f,
        border_strong: 0x2a4a72,
        foreground: 0xfffdf3,
        text_strong: 0xf2efe4,
        text_soft: 0xe0ddd2,
        text_muted: 0xa9b4c4,
        text_faint: 0x8c99ad,
        accent: 0x105aff,
        accent_text: 0x7aa5ff,
        accent_soft: 0xb8cfff,
        accent_strong: 0x0a47d1,
        on_accent: 0xffffff,
        bubble_own: 0x0f2f66,
        bubble_other: 0x112c50,
        reaction_on_own: 0x1a4590,
        mention_background: 0x16305a,
        mention_background_own: 0x0b2552,
        own_meta: 0xa8c0ea,
        own_read: 0xb8cfff,
        drop_background: 0x105aff14,
        selection: 0x105aff66,
        rule_own: 0x24468a,
        badge_muted: 0x2a4a72,
        toast_mention: 0x0f2a52,
        green: 0x22c55e,
        red: 0xef4444,
        red_soft: 0xf87171,
        red_tint: 0xfca5a5,
        amber: 0xffd44d,
        close_button_hover: 0xc42b1c,
        close_button_pressed: 0xb5271a,
        ..DARK_BASE
    },
    light: Palette {
        background: 0xebe7dd,
        surface: 0xf6f3ea,
        surface_raised: 0xfffdf3,
        row_hover: 0xfbf9f1,
        popup: 0xfffdf3,
        popup_hover: 0xf4f1e6,
        popup_nested: 0xfffdf3,
        popup_nested_hover: 0xefebe0,
        reply_surface: 0xfaf8f0,
        border: 0xe0dbcd,
        border_strong: 0xcdc7b6,
        foreground: 0x061a33,
        text_strong: 0x0b2240,
        text_soft: 0x1c3050,
        text_muted: 0x4f5c6e,
        text_faint: 0x6b7482,
        accent: 0x105aff,
        accent_text: 0x0d4fe0,
        accent_soft: 0x0a3a9e,
        accent_strong: 0x0a47d1,
        on_accent: 0xffffff,
        bubble_own: 0xdfe8fb,
        bubble_other: 0xfffdf3,
        reaction_on_own: 0xc3d5fa,
        mention_background: 0xe6eefc,
        mention_background_own: 0xc3d5fa,
        own_meta: 0x3e5274,
        own_read: 0x0d4fe0,
        drop_background: 0x105aff14,
        selection: 0x105aff40,
        rule_own: 0xb9cdf5,
        badge_muted: 0xcdc7b6,
        toast_mention: 0xe6eefc,
        green: 0x16a34a,
        red: 0xc81e1e,
        red_soft: 0xb91c1c,
        red_tint: 0x991b1b,
        amber: 0xc27c0e,
        close_button_hover: 0xc42b1c,
        close_button_pressed: 0xb5271a,
        ..LIGHT_BASE
    },
};

pub const HIGH_CONTRAST: Palette = Palette {
    shade: Shade::HighContrast,
    background: 0x000000,
    surface: 0x000000,
    surface_raised: 0x000000,
    row_hover: 0x003b40,
    popup: 0x000000,
    popup_hover: 0x003b40,
    popup_nested: 0x000000,
    popup_nested_hover: 0x003b40,
    reply_surface: 0x000000,
    border: 0xffffff,
    border_strong: 0xffffff,
    foreground: 0xffffff,
    text_strong: 0xffffff,
    text_soft: 0xffffff,
    text_muted: 0xffffff,
    text_faint: 0x3ff23f,
    accent: 0x1aebff,
    accent_text: 0xffff00,
    accent_soft: 0x1aebff,
    accent_strong: 0x1aebff,
    on_accent: 0x000000,
    bubble_own: 0x002e33,
    bubble_other: 0x000000,
    reaction_on_own: 0x003b40,
    mention_background: 0x000000,
    mention_background_own: 0x000000,
    own_meta: 0xffffff,
    own_read: 0x1aebff,
    drop_background: 0x1aebff26,
    selection: 0x1aebff80,
    rule_own: 0xffffff,
    badge_muted: 0xffffff,
    toast_mention: 0x000000,
    green: 0x3ff23f,
    red: 0xff4d4d,
    red_soft: 0xff4d4d,
    red_tint: 0xff4d4d,
    amber: 0xffff00,
    close_button_hover: 0xc4314b,
    close_button_pressed: 0xa72037,
    code_surface: 0x000000ff,
    code_header_border: 0xffffffff,
    inline_code_fill: 0x000000ff,
    inline_code_fill_own: 0x000000ff,
    quote_fill: 0x000000ff,
    inline_code_border: 0xffffffff,
    code_frame: 0xffffffff,
    table_header: 0x000000ff,
    ..DARK_BASE
};

pub const SCHEMES: [&ColorScheme; 9] = [
    &BRADY_TEAMS,
    &OCEAN,
    &FOREST,
    &PLUM,
    &GRAPHITE,
    &TEAMS,
    &RUSTY_TEAMS,
    &SSW,
    &ASF,
];

static ACTIVE_SCHEME: AtomicUsize = AtomicUsize::new(0);
static ACTIVE_SHADE: AtomicU8 = AtomicU8::new(0);

thread_local! {
    static THREAD_SCHEME: Cell<Option<usize>> = const { Cell::new(None) };
    static THREAD_SHADE: Cell<Option<Shade>> = const { Cell::new(None) };
}

pub fn default_scheme() -> &'static ColorScheme {
    SCHEMES[0]
}

pub fn scheme_by_id(id: &str) -> Option<&'static ColorScheme> {
    SCHEMES.into_iter().find(|scheme| scheme.id == id)
}

fn position(id: &str) -> usize {
    SCHEMES
        .iter()
        .position(|scheme| scheme.id == id)
        .unwrap_or(0)
}

pub fn active_scheme() -> &'static ColorScheme {
    let index = THREAD_SCHEME
        .with(Cell::get)
        .unwrap_or_else(|| ACTIVE_SCHEME.load(Ordering::Relaxed));
    SCHEMES[index.min(SCHEMES.len() - 1)]
}

pub fn active_shade() -> Shade {
    THREAD_SHADE
        .with(Cell::get)
        .unwrap_or_else(|| Shade::from_index(ACTIVE_SHADE.load(Ordering::Relaxed)))
}

pub fn active_palette() -> &'static Palette {
    active_scheme().palette(active_shade())
}

pub fn set_active_scheme(id: &str) {
    ACTIVE_SCHEME.store(position(id), Ordering::Relaxed);
}

pub fn set_active_shade(shade: Shade) {
    ACTIVE_SHADE.store(shade.index(), Ordering::Relaxed);
}

pub fn set_thread_scheme(id: Option<&str>) {
    THREAD_SCHEME.with(|cell| cell.set(id.map(position)));
}

pub fn set_thread_shade(shade: Option<Shade>) {
    THREAD_SHADE.with(|cell| cell.set(shade));
}

pub fn palettes() -> impl Iterator<Item = (&'static ColorScheme, &'static Palette)> {
    SCHEMES.into_iter().flat_map(|scheme| {
        Shade::ALL
            .into_iter()
            .map(move |shade| (scheme, scheme.palette(shade)))
    })
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    fn channel(hex: u32, shift: u32) -> f64 {
        let value = f64::from((hex >> shift) & 0xff) / 255.;
        if value <= 0.04045 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    }

    fn luminance(hex: u32) -> f64 {
        0.2126 * channel(hex, 16) + 0.7152 * channel(hex, 8) + 0.0722 * channel(hex, 0)
    }

    fn contrast(first: u32, second: u32) -> f64 {
        let (first, second) = (luminance(first), luminance(second));
        (first.max(second) + 0.05) / (first.min(second) + 0.05)
    }

    #[test]
    fn scheme_ids_and_names_are_unique() {
        let ids: HashSet<_> = SCHEMES.iter().map(|scheme| scheme.id).collect();
        let names: HashSet<_> = SCHEMES.iter().map(|scheme| scheme.name).collect();
        assert_eq!(ids.len(), SCHEMES.len());
        assert_eq!(names.len(), SCHEMES.len());
    }

    #[test]
    fn brady_teams_is_the_default() {
        assert_eq!(default_scheme().id, "bradyteams");
        assert_eq!(scheme_by_id("teams"), Some(&TEAMS));
        assert_eq!(scheme_by_id("solarized"), None);
    }

    #[test]
    fn teams_scheme_uses_the_teams_brand_ramp_in_both_shades() {
        assert_eq!(TEAMS.dark.accent_text, 0x7f85f5);
        assert_eq!(TEAMS.dark.bubble_own, 0x2f2f4a);
        assert_eq!(TEAMS.dark.surface, 0x1f1f1f);
        assert_eq!(TEAMS.light.accent, 0x5b5fc7);
        assert_eq!(TEAMS.light.bubble_own, 0xe8ebfa);
        assert_eq!(TEAMS.light.foreground, 0x242424);
        assert_eq!(TEAMS.light.background, 0xebebeb);
    }

    #[test]
    fn a_scheme_logo_is_a_bundled_asset_for_each_shade() {
        use gpui_kit::AssetSource as _;
        for scheme in SCHEMES {
            let Some(logo) = scheme.logo else { continue };
            for shade in Shade::ALL {
                let bytes = crate::assets::AppAssets
                    .load(logo.for_shade(shade))
                    .unwrap();
                assert!(
                    bytes.is_some_and(|bytes| bytes.starts_with(b"<svg")),
                    "{}",
                    scheme.id
                );
            }
        }
        assert_eq!(
            SSW.logo.unwrap().for_shade(Shade::Light),
            "symbols/ssw_logo_light.svg"
        );
        assert_eq!(
            ASF.logo.unwrap().for_shade(Shade::Dark),
            "symbols/asf_logo_dark.svg"
        );
        assert_eq!(
            ASF.logo.unwrap().for_shade(Shade::HighContrast),
            "symbols/asf_logo_dark.svg"
        );
    }

    #[test]
    fn a_scheme_logo_size_matches_its_svg_view_box() {
        use gpui_kit::AssetSource as _;
        for scheme in SCHEMES {
            let Some(logo) = scheme.logo else { continue };
            let (width, height) = logo.size;
            for shade in [Shade::Dark, Shade::Light] {
                let bytes = crate::assets::AppAssets
                    .load(logo.for_shade(shade))
                    .unwrap()
                    .unwrap();
                let svg = std::str::from_utf8(&bytes).unwrap();
                let view_box = svg.split("viewBox=\"").nth(1).unwrap();
                let numbers: Vec<f32> = view_box
                    .split('"')
                    .next()
                    .unwrap()
                    .split_whitespace()
                    .map(|number| number.parse().unwrap())
                    .collect();
                assert_eq!(
                    (numbers[2].round(), numbers[3].round()),
                    (f32::from(width), f32::from(height)),
                    "{}",
                    scheme.id
                );
            }
        }
        assert!((ASF.logo.unwrap().width_over_height() - 540. / 245.).abs() < 1e-6);
    }

    #[test]
    fn every_palette_names_its_own_shade() {
        for scheme in SCHEMES {
            for shade in Shade::ALL {
                assert_eq!(scheme.palette(shade).shade, shade, "{}", scheme.id);
            }
        }
    }

    #[test]
    fn dark_palettes_layer_their_surfaces_from_dark_to_light() {
        for scheme in SCHEMES {
            let palette = &scheme.dark;
            let layers = [
                palette.background,
                palette.surface,
                palette.reply_surface,
                palette.row_hover,
                palette.surface_raised,
                palette.popup,
                palette.popup_hover,
            ];
            assert!(
                layers.windows(2).all(|pair| pair[0] < pair[1]),
                "{} surfaces are not ordered dark to light",
                scheme.id
            );
            assert!(palette.popup_nested > palette.popup, "{}", scheme.id);
            assert!(
                palette.popup_nested_hover > palette.popup_nested,
                "{}",
                scheme.id
            );
        }
    }

    #[test]
    fn light_palettes_lift_islands_and_flyouts_off_the_window_ground() {
        for scheme in SCHEMES {
            let palette = &scheme.light;
            assert!(palette.background < palette.surface, "{}", scheme.id);
            assert!(palette.surface < palette.reply_surface, "{}", scheme.id);
            assert!(palette.surface < palette.popup, "{}", scheme.id);
            assert_ne!(palette.popup_hover, palette.popup, "{}", scheme.id);
            assert_ne!(
                palette.popup_nested_hover, palette.popup_nested,
                "{}",
                scheme.id
            );
            assert_ne!(palette.row_hover, palette.surface, "{}", scheme.id);
        }
    }

    #[test]
    fn text_stays_readable_on_every_surface_of_every_palette() {
        for (scheme, palette) in palettes() {
            let grounds = [
                palette.background,
                palette.surface,
                palette.reply_surface,
                palette.row_hover,
                palette.surface_raised,
                palette.popup,
                palette.bubble_other,
                palette.bubble_own,
            ];
            let checks = [
                ("foreground", palette.foreground, 4.5),
                ("text_soft", palette.text_soft, 4.5),
                ("text_muted", palette.text_muted, 3.),
                ("text_faint", palette.text_faint, 2.5),
                ("accent_text", palette.accent_text, 3.),
            ];
            for (name, text, minimum) in checks {
                for ground in grounds {
                    let ratio = contrast(text, ground);
                    assert!(
                        ratio >= minimum,
                        "{} {:?}: {name} #{text:06x} on #{ground:06x} is {ratio:.2}",
                        scheme.id,
                        palette.shade
                    );
                }
            }
            assert!(
                contrast(palette.on_accent, palette.accent) >= 4.5,
                "{} {:?}: on_accent",
                scheme.id,
                palette.shade
            );
            assert!(
                contrast(palette.own_meta, palette.bubble_own) >= 3.,
                "{} {:?}: own_meta",
                scheme.id,
                palette.shade
            );
        }
    }

    #[test]
    fn a_thread_override_wins_over_the_process_scheme() {
        set_thread_scheme(Some("teams"));
        assert_eq!(active_scheme().id, "teams");
        set_thread_shade(Some(Shade::Light));
        assert_eq!(active_palette(), &TEAMS.light);
        set_thread_shade(Some(Shade::HighContrast));
        assert_eq!(active_palette(), &HIGH_CONTRAST);
        set_thread_scheme(Some("unknown"));
        assert_eq!(active_scheme().id, "bradyteams");
        set_thread_scheme(None);
        set_thread_shade(None);
    }
}
