//! The real-time GPU avatar renderer.
//!
//! The window, palette, and surface chrome borrow the established
//! application shell: one retained native window, a 46 pt header over an
//! 8 pt-inset body, 28 pt control seats, brand accents from pinned
//! constants, and hairline edges. The stage renders the deterministic
//! engine's controls procedurally at the presentation rate.

use std::time::{Duration, Instant};

use avatar_core::{load_character_package, load_timeline, AnimationEngine, AnimationFrame};
use gpui::prelude::*;
use gpui::{
    div, px, size, App, Application, Bounds, Context, FocusHandle, Focusable, KeyBinding,
    Window, WindowBackgroundAppearance, WindowBounds, WindowDecorations,
    WindowOptions,
};

mod palette;
mod shell;
mod stage;

use palette::{Palette, INSET};
use shell::{header_bar, primary_seat, seat};

/// Options for one viewer window.
#[derive(Debug, Clone, Default)]
pub struct ViewerOptions {
    pub characters_root: std::path::PathBuf,
    pub character: String,
    pub timeline: Option<std::path::PathBuf>,
    pub controls_document: Option<std::path::PathBuf>,
    pub fps: u32,
    pub seed: u64,
}

gpui::actions!(viewer, [TogglePause, Restart, Quit]);

/// Requests emitted by the stage.
#[derive(Debug, PartialEq)]
pub enum ViewerEvent {
    /// The user asked to pause or resume playback.
    TogglePause,
    /// The user asked to restart from the beginning.
    Restart,
}

/// The viewer surface: header, stage, and status footer.
pub struct ViewerSurface {
    palette: Palette,
    focus: FocusHandle,
    engine: Result<AnimationEngine, String>,
    source: Source,
    fps: u32,
    started_at: Instant,
    paused_elapsed: Option<Duration>,
    paused: bool,
    last_frame: Option<AnimationFrame>,
}

#[derive(Debug, Clone, PartialEq)]
enum Source {
    CharacterTimeline,
    EmbeddedDemo,
}

impl gpui::EventEmitter<ViewerEvent> for ViewerSurface {}

impl ViewerSurface {
    pub fn new(options: ViewerOptions, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let palette = Palette::for_appearance(window.appearance(), false);
        let fps = if options.fps == 0 { 30 } else { options.fps };
        let (engine, source) = match Self::build_engine(&options) {
            Ok(engine) => (Ok(engine), Source::CharacterTimeline),
            Err(error) => {
                // Fail visible, not silent: fall back to the embedded demo
                // timeline and keep the reason on screen.
                match Self::demo_engine() {
                    Ok(engine) => (Ok(engine), Source::EmbeddedDemo),
                    Err(_) => (Err(error), Source::EmbeddedDemo),
                }
            }
        };
        let surface = Self {
            palette,
            focus: cx.focus_handle(),
            engine,
            source,
            fps,
            started_at: Instant::now(),
            paused_elapsed: None,
            paused: false,
            last_frame: None,
        };
        // Drive the presentation clock at the surface rate. Controls are
        // sampled from absolute time inside render, so nothing else needs
        // mutable frame state.
        let tick = Duration::from_secs_f64((1.0 / f64::from(surface.fps)).max(0.008));
        cx.spawn(async move |surface, cx| {
            loop {
                cx.background_executor().timer(tick).await;
                if surface.update(cx, |_, cx| cx.notify()).is_err() {
                    return;
                }
            }
        })
        .detach();
        surface
    }

    fn build_engine(options: &ViewerOptions) -> Result<AnimationEngine, String> {
        if options.controls_document.is_some() {
            return Err(
                "pass --timeline (a source timeline); --controls-document is accepted only alongside one"
                    .to_string(),
            );
        }
        let package = load_character_package(&options.characters_root, &options.character)
            .map_err(|error| error.to_string())?;
        let timeline_path = options.timeline.clone().ok_or_else(|| {
            "no timeline given; run `avatar render` with no --timeline for the demo".to_string()
        })?;
        let timeline = load_timeline(&timeline_path).map_err(|error| error.0)?;
        AnimationEngine::new(package.clone(), timeline, None, None).map_err(|error| error.0)
    }

    fn demo_engine() -> Result<AnimationEngine, String> {
        let characters_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../characters")
            .canonicalize()
            .map_err(|error| error.to_string())?;
        let package =
            load_character_package(&characters_root, "example").map_err(|error| error.to_string())?;
        AnimationEngine::new(package, demo_timeline(), None, None).map_err(|error| error.0)
    }

    fn presentation_time(&self) -> f64 {
        let Some(engine) = self.engine.as_ref().ok() else {
            return 0.0;
        };
        let duration = engine.duration();
        let elapsed = self.paused_elapsed.unwrap_or_else(|| self.started_at.elapsed());
        let seconds = elapsed.as_secs_f64();
        let period = duration.max(1.0 / f64::from(self.fps));
        seconds % period
    }

    fn current_frame(&mut self) -> Option<AnimationFrame> {
        let time = self.presentation_time();
        let engine = self.engine.as_ref().ok()?;
        // Frame index follows the presentation clock for status readouts only;
        // controls themselves are absolute-time.
        let frame_index = (time * f64::from(self.fps)) as u32;
        engine.sample(time, frame_index).ok()
    }

    fn toggle_pause(&mut self, _: &ViewerEvent, cx: &mut Context<Self>) {
        if self.paused {
            self.started_at = Instant::now() - self.paused_elapsed.unwrap_or_default();
            self.paused_elapsed = None;
        } else {
            self.paused_elapsed = Some(self.started_at.elapsed());
        }
        self.paused = !self.paused;
        cx.notify();
    }

    fn restart(&mut self, _: &ViewerEvent, cx: &mut Context<Self>) {
        self.started_at = Instant::now();
        self.paused_elapsed = None;
        self.paused = false;
        cx.notify();
    }
}

impl Focusable for ViewerSurface {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus.clone()
    }
}

impl gpui::Render for ViewerSurface {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl gpui::IntoElement {
        let colors = self.palette;
        let time = self.presentation_time();
        let frame = self.current_frame();
        self.last_frame = frame.clone();
        let paused = self.paused;
        let source = self.source.clone();
        let engine_error = self.engine.as_ref().err().cloned();
        let (duration, seed) = self
            .engine
            .as_ref()
            .ok()
            .map(|engine| (engine.duration(), engine.seed()))
            .unwrap_or((0.0, 0));

        div()
            .id("viewer.surface")
            .size_full()
            .flex()
            .flex_col()
            .bg(colors.backer())
            .text_color(colors.ink())
            .track_focus(&self.focus)
            .key_context("Viewer")
            .on_action(cx.listener(|surface, _: &TogglePause, window, cx| {
                surface.toggle_pause(&ViewerEvent::TogglePause, cx);
                let _ = window;
            }))
            .on_action(cx.listener(|surface, _: &Restart, window, cx| {
                surface.restart(&ViewerEvent::Restart, cx);
                let _ = window;
            }))
            .on_action(|_: &Quit, _window, cx| cx.quit())
            .child(header_bar(
                "Avatar Renderer",
                colors,
                vec![
                    primary_seat(
                        if paused { "Play" } else { "Pause" },
                        "viewer.pause",
                        colors,
                        cx.listener(|surface, _: &gpui::ClickEvent, window, cx| {
                            surface.toggle_pause(&ViewerEvent::TogglePause, cx);
                            let _ = window;
                        }),
                    ),
                    seat(
                        "Restart",
                        "viewer.restart",
                        colors,
                        cx.listener(|surface, _: &gpui::ClickEvent, window, cx| {
                            surface.restart(&ViewerEvent::Restart, cx);
                            let _ = window;
                        }),
                    ),
                ],
            ))
            .child(
                div()
                    .flex_1()
                    .px(px(INSET))
                    .py(px(INSET))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(match engine_error {
                        Some(error) => div()
                            .id("viewer.engine-error")
                            .flex()
                            .flex_col()
                            .gap_2()
                            .text_size(px(12.0))
                            .text_color(colors.muted())
                            .child(format!("Engine unavailable: {error}"))
                            .child("Showing the embedded demo timeline instead.")
                            .into_any_element(),
                        None => stage::stage(frame.clone(), colors),
                    }),
            )
            .child(
                div()
                    .px(px(INSET))
                    .pb(px(INSET))
                    .flex()
                    .items_center()
                    .justify_between()
                    .text_size(px(11.0))
                    .text_color(colors.muted())
                    .child(format!(
                        "{:.3}s / {:.3}s · {} fps · seed {} · {}",
                        time,
                        duration,
                        self.fps,
                        seed,
                        match source {
                            Source::CharacterTimeline => "character timeline",
                            Source::EmbeddedDemo => "embedded demo",
                        }
                    ))
                    .child(
                        frame
                            .as_ref()
                            .map(|frame| {
                                format!(
                                    "{} → {} ({:.0}%) · blink {:.2}/{:.2}",
                                    frame.primary_viseme,
                                    frame.secondary_viseme,
                                    frame.viseme_mix * 100.0,
                                    frame.eyes.left_blink,
                                    frame.eyes.right_blink,
                                )
                            })
                            .unwrap_or_else(|| "paused".to_string()),
                    ),
            )
    }
}

/// The embedded demo timeline used when no narration is supplied.
fn demo_timeline() -> serde_json::Value {
    let mut payload = serde_json::Map::new();
    payload.insert("schema_version".into(), 1.into());
    payload.insert("duration".into(), 2.0.into());
    payload.insert("seed".into(), 1729.into());
    payload.insert("animation_hz".into(), 30.0.into());
    payload.insert("blink_times".into(), serde_json::json!([0.45, 1.4]));
    payload.insert(
        "events".into(),
        serde_json::json!([
            {"time": 0.00, "viseme": "rest", "intensity": 0.0, "jaw_open": 0.0},
            {"time": 0.15, "viseme": "small", "intensity": 0.4, "jaw_open": 0.3},
            {"time": 0.35, "viseme": "medium", "intensity": 0.7, "jaw_open": 0.6},
            {"time": 0.55, "viseme": "closed", "intensity": 0.9, "jaw_open": 0.0},
            {"time": 0.70, "viseme": "round_o", "intensity": 0.8, "jaw_open": 0.7},
            {"time": 0.95, "viseme": "wide", "intensity": 0.7, "jaw_open": 0.8},
            {"time": 1.15, "viseme": "teeth", "intensity": 0.6, "jaw_open": 0.4},
            {"time": 1.35, "viseme": "closed", "intensity": 0.8, "jaw_open": 0.0},
            {"time": 1.55, "viseme": "round_u", "intensity": 0.6, "jaw_open": 0.4},
            {"time": 1.75, "viseme": "rest", "intensity": 0.0, "jaw_open": 0.0},
        ]),
    );
    let value = serde_json::Value::Object(payload);
    let mut object = value.as_object().expect("object").clone();
    object.insert(
        "control_timeline_sha256".into(),
        avatar_core::canonical_timeline_sha256(&value).into(),
    );
    serde_json::Value::Object(object)
}

/// Open one viewer window and run the application to completion.
pub fn run(options: ViewerOptions) -> Result<(), String> {
    let size = size(px(560.0), px(680.0));
    let application = Application::new();
    let _ = application.run(move |cx: &mut App| {
        cx.bind_keys([
            KeyBinding::new("space", TogglePause, Some("Viewer")),
            KeyBinding::new("r", Restart, Some("Viewer")),
            KeyBinding::new("ctrl-q", Quit, None),
        ]);
        let display_id = cx.primary_display().map(|display| display.id());
        let _ = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    display_id,
                    size,
                    cx,
                ))),
                titlebar: {
                    #[cfg(target_os = "macos")]
                    {
                        Some(gpui::TitlebarOptions {
                            appears_transparent: true,
                            ..Default::default()
                        })
                    }
                    #[cfg(not(target_os = "macos"))]
                    None
                },
                is_resizable: true,
                is_minimizable: true,
                window_background: WindowBackgroundAppearance::Transparent,
                // The shell paints its own contour inside transparent window
                // margins; GPUI otherwise asks the compositor for a frame.
                #[cfg(any(target_os = "linux", target_os = "freebsd"))]
                window_decorations: Some(WindowDecorations::Client),
                app_id: Some("dev.avatar.renderer".to_string()),
                ..Default::default()
            },
            |window, cx| {
                window.set_window_title("Avatar Renderer");
                cx.new(|cx| ViewerSurface::new(options.clone(), window, cx))
            },
        );
        cx.activate(true);
    });
    Ok(())
}
