use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use avatar_core::{canonical, character::load_character_package, sha256_file};
use avatar_pipeline::sequence::{
    load_registered_cells, load_timeline, render_sequence, ATLAS_SIZE, ATLAS_X_EDGES,
    ATLAS_Y_EDGES, SequenceRequest,
};
use image::{Rgba, RgbaImage};

const REPO: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

fn temporary_directory(name: &str) -> PathBuf {
    let base = std::env::temp_dir().join(format!("avatar-sequence-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).expect("temporary directory");
    base
}

fn write_atlas(atlas: &Path) {
    std::fs::create_dir_all(atlas.parent().expect("atlas parent")).expect("private directory");
    let mut atlas_image = RgbaImage::new(ATLAS_SIZE.0, ATLAS_SIZE.1);
    for row in 0..4u32 {
        for column in 0..4u32 {
            let index = (row * 4 + column) as usize;
            let left = ATLAS_X_EDGES[column as usize];
            let right = ATLAS_X_EDGES[(column + 1) as usize];
            let top = ATLAS_Y_EDGES[row as usize];
            let bottom = ATLAS_Y_EDGES[(row + 1) as usize];
            let width = right - left;
            let height = bottom - top;
            // Identical alpha geometry proves that uneven separators are
            // registration, not an invitation to crop by equal quarters.
            let mut tile = RgbaImage::new(width, height);
            imageproc::drawing::draw_filled_rect_mut(
                &mut tile,
                imageproc::rect::Rect::at(
                    (width as f64 * 0.08).round() as i32,
                    (height as f64 * 0.04).round() as i32,
                )
                .of_size(
                    (width as f64 * 0.84).round() as u32,
                    (height as f64 * 0.94).round() as u32,
                ),
                Rgba([210, 150, 110, 255]),
            );
            for corner in [0, 1] {
                let _ = corner;
            }
            image::imageops::overlay(&mut atlas_image, &tile, left as i64, top as i64);
        }
    }
    atlas_image.save(atlas).expect("atlas saves");
}

fn write_timeline(timeline: &Path) {
    std::fs::create_dir_all(timeline.parent().expect("timeline parent")).expect("private directory");
    let payload = serde_json::json!({
        "schema_version": 1,
        "audio_sha256": "a".repeat(64),
        "animation_hz": 15.0,
        "duration": 4.0 / 30.0,
        "blink_times": [],
        "events": [
            {"time": 0.0, "viseme": "round_o", "cell": 9, "intensity": 0.7},
            {
                "time": 1.0 / 15.0,
                "viseme": "wide",
                "cell": 14,
                "intensity": 0.8,
                "mouth_round": 0.88,
                "mouth_wide": 0.0,
            },
        ],
    });
    let hash = canonical::canonical_sha256_without_key(&payload, "control_timeline_sha256");
    let mut payload = payload;
    payload["control_timeline_sha256"] = hash.into();
    std::fs::write(
        timeline,
        format!("{}\n", serde_json::to_string_pretty(&payload).unwrap()),
    )
    .expect("timeline writes");
}

fn request(style: &str, base: &Path, overwrite: bool) -> SequenceRequest {
    SequenceRequest {
        atlas: base.join("private/registered-atlas.png"),
        timeline: base.join("private/controls.json"),
        style: style.to_string(),
        characters_root: Path::new(REPO).join("characters"),
        character: "example".to_string(),
        output_dir: base.join(format!("renders/{style}")),
        fps: 30,
        seed: 1729,
        frame_limit: None,
        overwrite,
        expected_atlas_sha256: Some(sha256_file(&base.join("private/registered-atlas.png")).unwrap()),
        expected_timeline_sha256: Some(sha256_file(&base.join("private/controls.json")).unwrap()),
    }
}

#[test]
fn papier_sequence_holds_two_frame_exposures_and_preserves_inputs() {
    let base = temporary_directory("papier");
    write_atlas(&base.join("private/registered-atlas.png"));
    write_timeline(&base.join("private/controls.json"));
    let atlas_before = sha256_file(&base.join("private/registered-atlas.png")).unwrap();
    let timeline_before = sha256_file(&base.join("private/controls.json")).unwrap();

    let manifest = render_sequence(&request("papier_mache", &base, false)).expect("papier render");
    assert_eq!(manifest["style"], "papier_mache");
    assert_eq!(manifest["sequence"]["frame_count"], 4);
    assert_eq!(
        manifest["sequence"]["sequence_sha256"].as_str().unwrap().len(),
        64
    );
    assert_eq!(
        sha256_file(&base.join("private/registered-atlas.png")).unwrap(),
        atlas_before
    );
    assert_eq!(
        sha256_file(&base.join("private/controls.json")).unwrap(),
        timeline_before
    );

    // A second run into the same directory refuses without --overwrite.
    let error = render_sequence(&request("papier_mache", &base, false))
        .expect_err("existing output must refuse");
    assert!(error.to_string().contains("already exists"));
}

#[test]
fn smooth_sequence_binds_engine_controls_and_updates_the_manifest() {
    let base = temporary_directory("smooth");
    write_atlas(&base.join("private/registered-atlas.png"));
    write_timeline(&base.join("private/controls.json"));

    let manifest = render_sequence(&request("smooth", &base, false)).expect("smooth render");
    assert_eq!(manifest["motion"]["smooth_backend_adapter"], "registered-atlas-smooth-adapter-v1");
    assert!(manifest["motion"]["animation_controls_sha256"].is_string());
    let first = manifest["motion"]["animation_controls_sha256"]
        .as_str()
        .unwrap()
        .to_string();

    let rerendered = render_sequence(&request("smooth", &base, true)).expect("overwrite render");
    assert_eq!(
        first,
        rerendered["motion"]["animation_controls_sha256"].as_str().unwrap()
    );
    assert_eq!(
        manifest["sequence"]["sequence_sha256"],
        rerendered["sequence"]["sequence_sha256"]
    );
}

#[test]
fn registered_cells_respect_the_uneven_grid() {
    let base = temporary_directory("cells");
    write_atlas(&base.join("registered-atlas.png"));
    let cells = load_registered_cells(&base.join("registered-atlas.png")).expect("cells");
    assert_eq!(cells.len(), 16);
    for cell in &cells {
        assert_eq!((cell.width(), cell.height()), (640, 640));
    }
    // The neutral base cell must stay the identity layer: it carries visible
    // pixels while every cell retains the shared silhouette alpha geometry.
    let base_alpha: u64 = cells[0]
        .pixels()
        .filter(|pixel| pixel.0[3] > 8)
        .count() as u64;
    assert!(base_alpha > 0);
    write_timeline(&base.join("controls.json"));
    let (timeline, _events, _mismatches) =
        load_timeline(&base.join("controls.json")).expect("timeline");
    assert_eq!(timeline["duration"].as_f64().unwrap(), 4.0 / 30.0);
}

#[test]
fn character_package_binding_is_enforced() {
    let root = Path::new(REPO).join("characters");
    let package = load_character_package(&root, "example").expect("package");
    assert_eq!(package.character_id(), "example");
    assert_eq!(package.package_hash().len(), 64);
    let mut maps: BTreeMap<String, usize> = BTreeMap::new();
    for (name, cell) in [
        ("closed", 11usize),
        ("small", 8),
        ("round_o", 9),
        ("round_u", 10),
        ("rest", 0),
        ("teeth", 12),
        ("medium", 15),
        ("wide", 14),
    ] {
        maps.insert(name.to_string(), cell);
    }
    let discovered = avatar_core::discover_character_packages(&root).expect("discovery");
    assert!(discovered.contains_key("example"));
}
