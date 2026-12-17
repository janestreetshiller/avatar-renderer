//! One command line for the avatar engine.
//!
//! `avatar` exposes the engine and offline proof pipeline as subcommands and
//! (with the `viewer` feature) opens the real-time GPU renderer window.

use std::path::PathBuf;

use clap::{Parser, Subcommand, ValueEnum};
use serde_json::Value;

#[derive(Parser)]
#[command(
    name = "avatar",
    version,
    about = "Deterministic audio-clock facial animation: engine, proof pipeline, and live renderer.",
    after_help = "Run `avatar render` for the real-time window. Every subcommand fails closed on hash or contract mismatches."
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Style {
    /// Continuous naturalized performance (canonical smooth profile).
    Smooth,
    /// Deliberately stepped stop-motion profile.
    PapierMache,
}

impl Style {
    fn key(self) -> &'static str {
        match self {
            Style::Smooth => "smooth",
            Style::PapierMache => "papier_mache",
        }
    }
}

#[derive(Subcommand)]
enum Command {
    /// Export the backend-neutral per-frame control document for one timeline.
    Controls {
        #[arg(long, default_value = "characters")]
        characters_root: PathBuf,
        #[arg(long, default_value = "example")]
        character: String,
        #[arg(long)]
        timeline: PathBuf,
        #[arg(long)]
        output: PathBuf,
        #[arg(long, default_value_t = 30)]
        fps: u32,
        #[arg(long)]
        seed: Option<u64>,
        #[arg(long)]
        expected_audio_sha256: Option<String>,
    },
    /// Render a deterministic RGBA portrait sequence from a registered atlas.
    Sequence {
        #[arg(long)]
        atlas: PathBuf,
        #[arg(long)]
        timeline: PathBuf,
        #[arg(long, value_enum)]
        style: Style,
        #[arg(long, default_value = "characters")]
        characters_root: PathBuf,
        #[arg(long, default_value = "example")]
        character: String,
        #[arg(long)]
        output_dir: PathBuf,
        #[arg(long, default_value_t = 30)]
        fps: u32,
        #[arg(long, default_value_t = 1729)]
        seed: u64,
        #[arg(long)]
        frame_limit: Option<usize>,
        #[arg(long)]
        overwrite: bool,
        #[arg(long)]
        expected_atlas_sha256: Option<String>,
        #[arg(long)]
        expected_timeline_sha256: Option<String>,
    },
    /// Prove private assets stay local, isolated, and untracked.
    Guard {
        #[arg(long)]
        repo: PathBuf,
        #[arg(long)]
        asset_manifest: Option<PathBuf>,
        #[arg(long)]
        report_json: Option<PathBuf>,
    },
    /// Back-test smooth eye controls recorded in a sequence manifest.
    ValidateEyes {
        #[arg(long)]
        manifest: PathBuf,
        #[arg(long, default_value = "characters")]
        characters_root: PathBuf,
        #[arg(long)]
        frames_root: Option<PathBuf>,
        #[arg(long)]
        report_json: PathBuf,
        #[arg(long)]
        report_md: Option<PathBuf>,
    },
    /// Validate a cryptographically bound dual-style proof.
    ValidateProof {
        #[arg(long)]
        repo: PathBuf,
        #[arg(long)]
        asset_manifest: PathBuf,
        #[arg(long)]
        proof_manifest: PathBuf,
        #[arg(long)]
        report_json: PathBuf,
        #[arg(long)]
        report_md: Option<PathBuf>,
    },
    /// Encode, bind, back-test, and package a matched dual-style proof.
    PackageProof {
        #[arg(long)]
        repo: PathBuf,
        #[arg(long)]
        asset_manifest: PathBuf,
        #[arg(long)]
        control: PathBuf,
        #[arg(long)]
        audio: PathBuf,
        #[arg(long, default_value = "narration")]
        audio_asset_id: String,
        #[arg(long, default_value = "expression_atlas")]
        expression_asset_id: String,
        #[arg(long)]
        papier_frames: PathBuf,
        #[arg(long)]
        smooth_frames: PathBuf,
        #[arg(long)]
        output: PathBuf,
        #[arg(long, default_value_t = 30)]
        fps: u32,
    },
    /// Open the real-time GPU renderer window.
    Render {
        #[arg(long, default_value = "characters")]
        characters_root: PathBuf,
        #[arg(long, default_value = "example")]
        character: String,
        #[arg(long)]
        timeline: Option<PathBuf>,
        #[arg(long)]
        controls_document: Option<PathBuf>,
        #[arg(long, default_value_t = 30)]
        fps: u32,
        #[arg(long, default_value_t = 1729)]
        seed: u64,
    },
}

fn print_json(payload: &Value) {
    println!("{}", serde_json::to_string_pretty(payload).expect("report serializes"));
}

fn write_report(path: &std::path::Path, payload: &Value) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    std::fs::write(path, format!("{}\n", serde_json::to_string_pretty(payload).expect("report serializes")))
        .map_err(|error| error.to_string())
}

fn main() {
    let cli = Cli::parse();
    if let Err(error) = run(cli) {
        eprintln!("avatar: {error}");
        std::process::exit(1);
    }
}

fn run(cli: Cli) -> Result<(), String> {
    match cli.command {
        Command::Controls {
            characters_root,
            character,
            timeline,
            output,
            fps,
            seed,
            expected_audio_sha256,
        } => {
            let request = avatar_pipeline::controls::ControlsRequest {
                characters_root,
                character,
                timeline,
                output,
                fps,
                seed,
                expected_audio_sha256,
            };
            let document = avatar_pipeline::controls::build(&request).map_err(|error| error.to_string())?;
            print_json(&avatar_pipeline::controls::summary(&document));
            Ok(())
        }
        Command::Sequence {
            atlas,
            timeline,
            style,
            characters_root,
            character,
            output_dir,
            fps,
            seed,
            frame_limit,
            overwrite,
            expected_atlas_sha256,
            expected_timeline_sha256,
        } => {
            let request = avatar_pipeline::sequence::SequenceRequest {
                atlas,
                timeline,
                style: style.key().to_string(),
                characters_root,
                character,
                output_dir,
                fps,
                seed,
                frame_limit,
                overwrite,
                expected_atlas_sha256,
                expected_timeline_sha256,
            };
            let manifest = avatar_pipeline::sequence::render_sequence(&request)
                .map_err(|error| error.to_string())?;
            print_json(&serde_json::json!({
                "style": manifest["style"],
                "frame_count": manifest["sequence"]["frame_count"],
                "sequence_sha256": manifest["sequence"]["sequence_sha256"],
            }));
            Ok(())
        }
        Command::Guard {
            repo,
            asset_manifest,
            report_json,
        } => {
            let report = match &asset_manifest {
                Some(manifest) => avatar_pipeline::asset_guard::validate_private_assets(
                    &repo,
                    manifest,
                    None,
                ),
                None => avatar_pipeline::asset_guard::validate_repository_policy(&repo, None),
            }
            .map_err(|error| error.to_string())?;
            if let Some(report_json) = report_json {
                write_report(&report_json, &report)?;
            }
            let checks = report["checks"].as_array().cloned().unwrap_or_default();
            let passed = checks.iter().filter(|check| check["passed"].as_bool().unwrap_or(false)).count();
            println!(
                "{}: {passed}/{} asset-policy checks ({})",
                if report["passed"].as_bool().unwrap_or(false) { "PASS" } else { "FAIL" },
                checks.len(),
                report["mode"].as_str().unwrap_or_default()
            );
            if !report["passed"].as_bool().unwrap_or(false) {
                return Err("asset guard failed".to_string());
            }
            Ok(())
        }
        Command::ValidateEyes {
            manifest,
            characters_root,
            frames_root,
            report_json,
            report_md,
        } => {
            let report = avatar_pipeline::eye_validation::validate_manifest(
                &manifest,
                &characters_root,
                frames_root.as_deref(),
            )
            .map_err(|error| error.to_string())?;
            write_report(&report_json, &report)?;
            if let Some(report_md) = report_md {
                std::fs::write(
                    &report_md,
                    avatar_pipeline::eye_validation::markdown_report(&report),
                )
                .map_err(|error| error.to_string())?;
            }
            println!(
                "{}: {} frames",
                if report["passed"].as_bool().unwrap_or(false) { "PASS" } else { "FAIL" },
                report["frame_count"]
            );
            if !report["passed"].as_bool().unwrap_or(false) {
                return Err("eye back-test failed".to_string());
            }
            Ok(())
        }
        Command::ValidateProof {
            repo,
            asset_manifest,
            proof_manifest,
            report_json,
            report_md,
        } => {
            let report = avatar_pipeline::proof::validate_dual_style_proof(
                &repo,
                &asset_manifest,
                &proof_manifest,
            )
            .map_err(|error| error.to_string())?;
            write_report(&report_json, &report)?;
            if let Some(report_md) = report_md {
                std::fs::write(&report_md, avatar_pipeline::proof::markdown_report(&report))
                    .map_err(|error| error.to_string())?;
            }
            let checks = report["checks"].as_array().cloned().unwrap_or_default();
            let passed = checks.iter().filter(|check| check["passed"].as_bool().unwrap_or(false)).count();
            println!(
                "{}: {passed}/{} checks",
                if report["passed"].as_bool().unwrap_or(false) { "PASS" } else { "FAIL" },
                checks.len()
            );
            if !report["passed"].as_bool().unwrap_or(false) {
                return Err("proof validation failed".to_string());
            }
            Ok(())
        }
        Command::PackageProof {
            repo,
            asset_manifest,
            control,
            audio,
            audio_asset_id,
            expression_asset_id,
            papier_frames,
            smooth_frames,
            output,
            fps,
        } => {
            let request = avatar_pipeline::proof::PackageRequest {
                repo,
                asset_manifest,
                control,
                audio,
                audio_asset_id,
                expression_asset_id,
                papier_frames,
                smooth_frames,
                output,
                fps,
            };
            let result = avatar_pipeline::proof::package(&request).map_err(|error| error.to_string())?;
            print_json(&result);
            if !result["passed"].as_bool().unwrap_or(false) {
                return Err("proof packaging failed".to_string());
            }
            Ok(())
        }
        Command::Render {
            characters_root,
            character,
            timeline,
            controls_document,
            fps,
            seed,
        } => {
            avatar_viewer::run(avatar_viewer::ViewerOptions {
                characters_root,
                character,
                timeline,
                controls_document,
                fps,
                seed,
            })
            .map_err(|error| error.to_string())
        }
    }
}
