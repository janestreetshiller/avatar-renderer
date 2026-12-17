//! Borrowed surface chrome: the header bar and control seats.
//!
//! Geometry and material follow the established shell: a 46 pt header with a
//! hairline bottom edge, 28 pt seats with ink-opacity fills, family-mapped
//! radii, and a focus outline in ink.

use gpui::prelude::*;
use gpui::{div, px, ClickEvent, SharedString};

use crate::palette::{CONTROL, HEADER_HEIGHT, INSET, RIM, TITLE_TEXT_SIZE};

/// One control seat bound to a click listener.
pub fn seat<Label, F>(
    label: Label,
    id: &'static str,
    colors: crate::palette::Palette,
    on_click: F,
) -> gpui::AnyElement
where
    Label: Into<SharedString>,
    F: Fn(&ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static,
{
    seat_with_style(label, id, colors, on_click, false)
}

/// The primary action seat, painted with the pinned brand constants.
pub fn primary_seat<Label, F>(
    label: Label,
    id: &'static str,
    colors: crate::palette::Palette,
    on_click: F,
) -> gpui::AnyElement
where
    Label: Into<SharedString>,
    F: Fn(&ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static,
{
    seat_with_style(label, id, colors, on_click, true)
}

fn seat_with_style<Label, F>(
    label: Label,
    id: &'static str,
    colors: crate::palette::Palette,
    on_click: F,
    primary: bool,
) -> gpui::AnyElement
where
    Label: Into<SharedString>,
    F: Fn(&ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static,
{
    let (background, foreground) = if primary {
        (colors.action_background(), colors.action_foreground())
    } else {
        (colors.ink().opacity(0.06), colors.ink())
    };
    div()
        .id(id)
        .flex()
        .items_center()
        .h(px(CONTROL))
        .px(px(10.0))
        .rounded(px(RIM))
        .bg(background)
        .border_1()
        .border_color(colors.ink().opacity(0.0))
        .text_size(px(12.0))
        .text_color(foreground)
        .hover(|element| element.bg(background.opacity(if primary { 0.85 } else { 0.10 })))
        .focus(|element| element.border_color(colors.ink().opacity(0.65)))
        .on_click(on_click)
        .child(label.into())
        .into_any_element()
}

/// The surface header: title left, trailing seats right.
pub fn header_bar(
    title: &'static str,
    colors: crate::palette::Palette,
    trailing: Vec<gpui::AnyElement>,
) -> gpui::AnyElement {
    let mut bar = div()
        .h(px(HEADER_HEIGHT))
        .flex()
        .items_center()
        .px(px(INSET + 4.0))
        .gap_2()
        .border_b_1()
        .border_color(colors.edge())
        .child(
            div()
                .flex_1()
                .text_size(px(TITLE_TEXT_SIZE))
                .text_color(colors.ink())
                .child(title),
        );
    for element in trailing {
        bar = bar.child(element);
    }
    bar.into_any_element()
}
