//! The avatar stage: one procedural head driven entirely by engine controls.
//!
//! The stage renders the rig contract — mouth, gaze, blink, lids, and
//! restrained head motion — as layered rounded surfaces. It owns no private
//! data and no second theme: chrome colors come from the borrowed palette,
//! and the character's presentation tones are fixed content constants, the
//! same distinction the established shell draws between theme and content.

use gpui::prelude::*;
use gpui::{div, px, relative, AnyElement, SharedString};

use crate::palette::{CROWN, Palette};

/// Fixed content tones for the procedural head. Content, not theme.
#[derive(Debug, Clone, Copy)]
struct Tones {
    skin: gpui::Hsla,
    hair: gpui::Hsla,
    blush: gpui::Hsla,
}

fn tones() -> Tones {
    Tones {
        skin: gpui::hsla(0.062, 0.48, 0.72, 1.0),
        hair: gpui::hsla(0.05, 0.42, 0.24, 1.0),
        blush: gpui::hsla(0.02, 0.55, 0.62, 1.0),
    }
}

const STAGE_SIZE: f32 = 420.0;

/// Render one frame of controls as the procedural stage.
pub fn stage(frame: Option<avatar_core::AnimationFrame>, colors: Palette) -> AnyElement {
    let container = div()
        .id("avatar.stage")
        .w(px(STAGE_SIZE))
        .h(px(STAGE_SIZE))
        .rounded(px(CROWN))
        .bg(colors.well())
        .border_1()
        .border_color(colors.edge())
        .overflow_hidden()
        .flex()
        .items_center()
        .justify_center();

    let Some(frame) = frame else {
        return container.into_any_element();
    };

    // Head motion: normalized rig controls mapped to restrained offsets.
    let yaw_pixels = frame.head.yaw * 14.0;
    let pitch_pixels = frame.head.pitch * 8.0;
    let roll_pixels = frame.head.roll * 5.0;

    // Eye geometry (pixels on the stage).
    let eye_width = 60.0_f64;
    let eye_height = 34.0_f64;
    let iris_size = 22.0_f64;
    let max_gaze_x = eye_width * 0.5 - iris_size * 0.5 - 2.0;
    let max_gaze_y = eye_height * 0.5 - iris_size * 0.5 - 2.0;

    let eyes = [("left", 0), ("right", 1)].map(|(side, _)| {
        let (gaze_x, gaze_y, blink, upper_lid, lower_lid) = if side == "left" {
            (
                frame.eyes.left_gaze_x,
                frame.eyes.left_gaze_y,
                frame.eyes.left_blink,
                frame.eyes.left_upper_lid,
                frame.eyes.left_lower_lid,
            )
        } else {
            (
                frame.eyes.right_gaze_x,
                frame.eyes.right_gaze_y,
                frame.eyes.right_blink,
                frame.eyes.right_upper_lid,
                frame.eyes.right_lower_lid,
            )
        };
        let gaze_pixels_x = gaze_x * max_gaze_x;
        let gaze_pixels_y = gaze_y * max_gaze_y;
        let upper_closure = blink.max(upper_lid.min(1.0)) * eye_height * 0.5;
        let lower_closure = blink.max(lower_lid.min(1.0)) * eye_height * 0.5;
        div()
            .id(SharedString::from(format!("avatar.eye-{side}")))
            .relative()
            .w(px(eye_width as f32))
            .h(px(eye_height as f32))
            .rounded_full()
            .bg(colors.ink().opacity(0.06))
            .overflow_hidden()
            .child(
                div()
                    .absolute()
                    .left(
                        relative(((0.5 + gaze_pixels_x / eye_width) as f32).clamp(0.1, 0.9)),
                    )
                    .top(
                        relative(((0.5 + gaze_pixels_y / eye_height) as f32).clamp(0.1, 0.9)),
                    )
                    .w(px(iris_size as f32))
                    .h(px(iris_size as f32))
                    .rounded_full()
                    .bg(colors.ink())
                    .child(
                        div()
                            .absolute()
                            .top(px(3.0))
                            .left(px(3.0))
                            .w(px(7.0))
                            .h(px(7.0))
                            .rounded_full()
                            .bg(colors.sheet().opacity(0.9)),
                    ),
            )
            // Upper lid: a skin-toned sheet sliding down over the iris.
            .child(
                div()
                    .absolute()
                    .top(px((upper_closure - eye_height - 2.0) as f32))
                    .w_full()
                    .h(px((eye_height + 4.0) as f32))
                    .bg(tones().skin),
            )
            // Lower lid sliding up.
            .child(
                div()
                    .absolute()
                    .top(px((eye_height - lower_closure + 2.0) as f32))
                    .w_full()
                    .h(px((eye_height + 4.0) as f32))
                    .bg(tones().skin),
            )
    });
    let [left_eye, right_eye] = eyes;

    let mouth_width = 96.0_f64;
    let lip_round = frame.mouth.lip_round;
    let lip_wide = frame.mouth.lip_wide;
    let mouth_height = 12.0 + frame.mouth.jaw_open * 44.0;
    let mouth = div()
        .id("avatar.mouth")
        .relative()
        .w(px((mouth_width * (1.0 + 0.12 * lip_wide - 0.22 * lip_round).clamp(0.5, 1.3)) as f32))
        .h(px(mouth_height as f32))
        .rounded_full()
        .bg(colors.ink().opacity(0.85))
        .overflow_hidden()
        .when(frame.mouth.teeth_show > 0.05, |mouth| {
            mouth.child(
                div()
                    .absolute()
                    .top(px(1.0))
                    .left(px((mouth_width * 0.2) as f32))
                    .w(px((mouth_width * 0.6) as f32))
                    .h(px((frame.mouth.teeth_show * 8.0) as f32))
                    .rounded(px(2.0))
                    .bg(colors.sheet()),
            )
        })
        .when(frame.mouth.tongue_show > 0.1, |mouth| {
            mouth.child(
                div()
                    .absolute()
                    .bottom(px(1.0))
                    .left(px((mouth_width * 0.32) as f32))
                    .w(px((mouth_width * 0.36) as f32))
                    .h(px((frame.mouth.tongue_show * 7.0) as f32))
                    .rounded(px(3.0))
                    .bg(colors.accent().opacity(0.55)),
            )
        });

    // Brows lift a few pixels with speech emphasis; roll nudges them apart.
    let brow_offset = (frame.eyes.emphasis * 4.0) as f32;
    let roll_pixels = roll_pixels as f32;
    let left_brow = div()
        .id("avatar.brow-left")
        .w(px(34.0))
        .h(px(5.0))
        .rounded_full()
        .bg(colors.ink().opacity(0.55))
        .mb(px(10.0))
        .mt(px(-brow_offset - roll_pixels));
    let right_brow = div()
        .id("avatar.brow-right")
        .w(px(34.0))
        .h(px(5.0))
        .rounded_full()
        .bg(colors.ink().opacity(0.55))
        .mb(px(10.0))
        .mt(px(-brow_offset));

    container.child(
        div()
            .id("avatar.head")
            .relative()
            .w(px(280.0))
            .h(px(280.0))
            .rounded(px(96.0))
            .bg(tones().skin)
            .shadow_sm()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .child(
                div()
                    .absolute()
                    .top(px((18.0 + pitch_pixels) as f32))
                    .left(px((24.0 + yaw_pixels) as f32))
                    .w(px(232.0))
                    .h(px(64.0))
                    .rounded(px(40.0))
                    .bg(tones().hair)
                    .child(
                        div()
                            .absolute()
                            .bottom(px(-8.0))
                            .left(px(40.0))
                            .right(px(40.0))
                            .h(px(26.0))
                            .rounded_b(px(18.0))
                            .bg(tones().skin),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .child(div().flex().flex_col().items_center().child(left_brow).child(right_brow))
                    .child(
                        div()
                            .flex()
                            .gap(px(44.0))
                            .mt(px(-4.0))
                            .child(left_eye)
                            .child(right_eye),
                    )
                    .child(
                        div()
                            .mt(px(28.0))
                            .flex()
                            .flex_col()
                            .items_center()
                            .child(mouth)
                            .child(
                                div()
                                    .mt(px(18.0))
                                    .w(px(28.0))
                                    .h(px(20.0))
                                    .rounded_full()
                                    .bg(tones().blush),
                            ),
                    ),
            ),
    )
    .into_any_element()
}
