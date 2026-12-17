//! The borrowed application palette.
//!
//! Roles are derived exactly as the established shell derives them: brand
//! constants are pinned here as the single source of truth (never re-typed
//! per component), surfaces keep at least 4.5:1 text contrast, and content
//! colors are never a second theme.

use gpui::{hsla, rgb, Hsla};

/// Pinned brand constants (design-core "signal" family).
pub mod brand {
    /// The one brand signal; used for accents, selection and focus.
    pub const SIGNAL: u32 = 0xF17B33;
    /// Action seat background.
    pub const ACTION_BACKGROUND: u32 = 0xB8460A;
    /// Foreground on action seats.
    pub const ACTION_FOREGROUND: u32 = 0xFFFFFF;
}

/// The palette role table a surface reads.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Palette {
    pub dark: bool,
}

impl Palette {
    /// Resolve the palette for the window appearance and a preference.
    pub fn for_appearance(appearance: gpui::WindowAppearance, dark: bool) -> Self {
        let native_dark = matches!(
            appearance,
            gpui::WindowAppearance::Dark | gpui::WindowAppearance::VibrantDark
        );
        Self { dark: dark || native_dark }
    }

    fn surface_tone(&self, lightness: f32, saturation: f32) -> Hsla {
        hsla(
            0.075,
            saturation,
            if self.dark { lightness } else { 1.0 - lightness * 0.45 },
            1.0,
        )
    }

    /// Rear surface behind the window body.
    pub fn backer(&self) -> Hsla {
        self.surface_tone(0.066, 0.80)
    }

    /// Sheet surface for cards and popovers.
    pub fn sheet(&self) -> Hsla {
        self.surface_tone(0.115, 0.97)
    }

    /// Recessed well behind the stage.
    pub fn well(&self) -> Hsla {
        self.surface_tone(0.16, 0.92)
    }

    /// Primary ink.
    pub fn ink(&self) -> Hsla {
        hsla(0.0, 0.0, if self.dark { 0.94 } else { 0.07 }, 1.0)
    }

    /// Secondary ink.
    pub fn muted(&self) -> Hsla {
        hsla(0.0, 0.0, if self.dark { 0.62 } else { 0.40 }, 1.0)
    }

    /// Hairline edges.
    pub fn edge(&self) -> Hsla {
        hsla(
            0.0,
            0.0,
            if self.dark { 1.0 } else { 0.0 },
            if self.dark { 0.07 } else { 0.10 },
        )
    }

    /// The brand signal accent.
    pub fn accent(&self) -> Hsla {
        rgb(brand::SIGNAL).into()
    }

    /// Action seat background.
    pub fn action_background(&self) -> Hsla {
        rgb(brand::ACTION_BACKGROUND).into()
    }

    /// Foreground on action seats.
    pub fn action_foreground(&self) -> Hsla {
        rgb(brand::ACTION_FOREGROUND).into()
    }
}

/// Control seat size (points).
pub const CONTROL: f32 = 28.0;
/// The rounded shell crown radius.
pub const CROWN: f32 = 26.0;
/// Interior rim radius.
pub const RIM: f32 = 8.0;
/// Header height for surface chrome.
pub const HEADER_HEIGHT: f32 = 46.0;
/// Body inset around surface content.
pub const INSET: f32 = 8.0;
/// Title text size in the surface header.
pub const TITLE_TEXT_SIZE: f32 = 16.0;
