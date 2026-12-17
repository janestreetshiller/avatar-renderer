#!/usr/bin/env python3
"""Execute one validated, private-input Blender render job.

The adapter is intentionally stdlib-only until Blender is needed. A separately
provisioned system Python generates the derived RGBA portrait sequence; this
process then opens the approved checked-in ``.blend`` with auto-execution
disabled, relinks that sequence without packing it, and renders the authored
scene. Original inputs remain read-only and generated state is confined to the
job's isolated directory below ``/render-output``.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import math
import os
import re
import shutil
import subprocess
import sys
from pathlib import Path
from typing import Any


STYLE_BY_PROFILE = {
    "configs/styles/papier_mache.json": "papier_mache",
    "configs/styles/smooth.json": "smooth",
}
EXPECTED_SCENE_NAME = {
    "papier_mache": "PortraitCard_papier_mache",
    "smooth": "PortraitCard_smooth",
}
RENDER_OUTPUT_ROOT = Path("/render-output")
SEQUENCE_IMAGE_NAME = "PortraitSequence_EXTERNAL"
SHA256_RE = re.compile(r"^[0-9a-f]{64}$")
JOB_ID_RE = re.compile(r"^[a-z0-9][a-z0-9._-]{0,63}$")
ASSET_ID_RE = re.compile(
    r"^(?:[a-z][a-z0-9_]{1,63}|charasset:[a-z][a-z0-9_-]{1,47}:[a-z][a-z0-9_]{1,63})$"
)
CHARACTER_ID_RE = re.compile(r"^[a-z][a-z0-9_-]{1,47}$")
AV_START_TOLERANCE_SECONDS = 0.010


def parse_args() -> argparse.Namespace:
    arguments = sys.argv[sys.argv.index("--") + 1 :] if "--" in sys.argv else []
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--job", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    return parser.parse_args(arguments)


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def canonical_payload_sha256(payload: dict[str, Any], excluded_key: str | None = None) -> str:
    if excluded_key is not None:
        payload = {key: value for key, value in payload.items() if key != excluded_key}
    canonical = json.dumps(payload, sort_keys=True, separators=(",", ":")).encode("utf-8")
    return hashlib.sha256(canonical).hexdigest()


def run_redacted(command: list[str], cwd: Path, label: str) -> None:
    """Run a derived-data step without echoing hashes or private input paths."""
    process = subprocess.run(
        command,
        cwd=cwd,
        check=False,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    if process.returncode:
        raise RuntimeError(f"{label} failed with status {process.returncode}")


def load_json_object(path: Path, label: str) -> dict[str, Any]:
    try:
        payload = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, UnicodeDecodeError, json.JSONDecodeError) as error:
        raise ValueError(f"Cannot read {label}") from error
    if not isinstance(payload, dict):
        raise ValueError(f"{label} must contain a JSON object")
    return payload


def load_job(path: Path) -> dict[str, Any]:
    payload = load_json_object(path, "render job")
    if payload.get("schema_version") != "1.0":
        raise ValueError("Render job must be a schema-version 1.0 object")
    return payload


def require_object(payload: dict[str, Any], key: str) -> dict[str, Any]:
    value = payload.get(key)
    if not isinstance(value, dict):
        raise ValueError(f"Render job field {key!r} must be an object")
    return value


def assert_private_path(value: Any) -> Path:
    if not isinstance(value, str) or not value.startswith("/private-inputs/"):
        raise ValueError("Every private input mount_path must begin with /private-inputs/")
    try:
        path = Path(value).resolve(strict=True)
        private_root = Path("/private-inputs").resolve(strict=True)
    except OSError as error:
        raise ValueError("Declared private input cannot be resolved") from error
    try:
        path.relative_to(private_root)
    except ValueError as error:
        raise ValueError("Private input resolves outside /private-inputs") from error
    if not path.is_file():
        raise ValueError("Declared private input is not a regular file")
    return path


def assert_hash(path: Path, expected: Any, label: str) -> str:
    if not isinstance(expected, str) or not SHA256_RE.fullmatch(expected):
        raise ValueError(f"{label} has no valid SHA-256 assertion")
    try:
        actual = sha256_file(path)
    except OSError as error:
        raise ValueError(f"{label} cannot be measured") from error
    if actual != expected:
        raise ValueError(f"{label} SHA-256 mismatch")
    return actual


def find_binary(name: str, preferred: list[Path] | None = None) -> str:
    for path in preferred or []:
        if path.is_file() and os.access(path, os.X_OK):
            return str(path)
    resolved = shutil.which(name)
    if not resolved:
        raise RuntimeError(f"Required executable not found: {name}")
    return resolved


def canonical_output_path(declared: Any, requested: Path) -> Path:
    required_prefix = f"{RENDER_OUTPUT_ROOT}/"
    if not isinstance(declared, str) or not declared.startswith(required_prefix):
        raise ValueError("Render job output.directory must begin with /render-output/")
    declared_path = Path(declared)
    if any(part in {".", ".."} for part in declared_path.parts):
        raise ValueError("Render job output.directory cannot contain traversal components")
    root = RENDER_OUTPUT_ROOT.resolve(strict=True)
    declared_canonical = declared_path.resolve(strict=False)
    requested_canonical = requested.expanduser().resolve(strict=False)
    try:
        declared_relative = declared_canonical.relative_to(root)
        requested_canonical.relative_to(root)
    except ValueError as error:
        raise ValueError("Render output resolves outside /render-output") from error
    if not declared_relative.parts:
        raise ValueError("A job may not use the /render-output root directly")
    if declared_canonical != requested_canonical:
        raise ValueError("--output does not match render job output.directory")
    if requested.exists() and requested.is_symlink():
        raise ValueError("Render output directory may not be a symbolic link")
    return requested_canonical


def load_style_profile(repo: Path, profile_name: Any, job_render: Any) -> dict[str, Any]:
    if profile_name not in STYLE_BY_PROFILE:
        raise ValueError("Render job references an unsupported style profile")
    profile_path = repo / str(profile_name)
    profile = load_json_object(profile_path, "style profile")
    style = STYLE_BY_PROFILE[str(profile_name)]
    if profile.get("schema_version") != "1.0" or profile.get("style_id") != style:
        raise ValueError("Style profile identity does not match the selected style")
    render = profile.get("render")
    if not isinstance(render, dict):
        raise ValueError("Style profile render field must be an object")
    required = {
        "engine",
        "target_fps",
        "control_evaluation_hz",
        "samples",
        "motion_blur",
        "view_transform",
        "look",
        "transparent_background",
    }
    if not required.issubset(render):
        raise ValueError("Style profile render block is incomplete")
    if render["engine"] != "BLENDER_EEVEE_NEXT":
        raise ValueError("The approved portrait scenes require BLENDER_EEVEE_NEXT")
    try:
        target_fps = int(render["target_fps"])
        control_evaluation_hz = int(render["control_evaluation_hz"])
        samples = int(render["samples"])
    except (TypeError, ValueError) as error:
        raise ValueError("Style profile fps and samples must be integers") from error
    if target_fps != 30 or control_evaluation_hz not in {15, 30} or not 1 <= samples <= 8192:
        raise ValueError("The approved style profile requires 30 fps and valid render samples")
    motion_blur = render["motion_blur"]
    transparent = render["transparent_background"]
    if not isinstance(motion_blur, bool) or not isinstance(transparent, bool):
        raise ValueError("Style profile motion blur and transparency must be booleans")
    if transparent:
        raise ValueError("The approved portrait-card scenes require an opaque background")
    shutter = render.get("motion_blur_shutter", 0.5)
    try:
        shutter = float(shutter)
    except (TypeError, ValueError) as error:
        raise ValueError("Style profile motion-blur shutter must be numeric") from error
    if not math.isfinite(shutter) or not 0.0 <= shutter <= 1.0:
        raise ValueError("Style profile motion-blur shutter must be between 0 and 1")
    if not isinstance(render["view_transform"], str) or not isinstance(render["look"], str):
        raise ValueError("Style profile color-management values must be strings")

    if job_render is None:
        job_render = {}
    if not isinstance(job_render, dict):
        raise ValueError("Render job render field must be an object")
    if job_render.get("device", "CPU") != "CPU":
        raise ValueError("The private worker contract currently permits CPU jobs only")
    comparisons = {
        "engine": render["engine"],
        "samples": samples,
        "transparent": transparent,
    }
    for key, expected in comparisons.items():
        if key in job_render and job_render[key] != expected:
            raise ValueError(f"Render job {key} conflicts with the approved style profile")
    return {
        "path": profile_path,
        "sha256": sha256_file(profile_path),
        "style": style,
        "engine": render["engine"],
        # Blender 5.x exposes Eevee Next under the runtime enum
        # ``BLENDER_EEVEE`` even though the profile uses its product name.
        "runtime_engine": "BLENDER_EEVEE",
        "fps": target_fps,
        "control_evaluation_hz": control_evaluation_hz,
        "samples": samples,
        "motion_blur": motion_blur,
        "motion_blur_shutter": shutter,
        "view_transform": render["view_transform"],
        "look": render["look"],
        "transparent": transparent,
    }


def load_scene_contract(repo: Path, style: str, declared_blend: Any, camera: Any) -> dict[str, Any]:
    expected_relative = f"blender/scenes/portrait-{style.replace('_', '-')}.blend"
    if declared_blend != expected_relative:
        raise ValueError(f"Render job must bind the approved scene {expected_relative}")
    if camera != "PortraitCamera":
        raise ValueError("Render job camera must be PortraitCamera")
    blend_path = repo / expected_relative
    sidecar_path = blend_path.with_suffix(".scene.json")
    if not blend_path.is_file() or not sidecar_path.is_file():
        raise ValueError("Approved scene or its provenance sidecar is missing")
    sidecar = load_json_object(sidecar_path, "approved-scene sidecar")
    blend = sidecar.get("blend")
    external = sidecar.get("external_sequence")
    render = sidecar.get("render")
    if (
        sidecar.get("schema_version") != 1
        or sidecar.get("style") != style
        or not isinstance(blend, dict)
        or not isinstance(external, dict)
        or not isinstance(render, dict)
    ):
        raise ValueError("Approved-scene sidecar has an invalid identity")
    expected_hash = blend.get("sha256")
    if blend.get("path") != blend_path.name or not isinstance(expected_hash, str):
        raise ValueError("Approved-scene sidecar does not bind the selected .blend")
    actual_hash = assert_hash(blend_path, expected_hash, "approved scene")
    if (
        blend.get("private_source_assets_embedded") is not False
        or int(blend.get("packed_images", -1)) != 0
        or int(blend.get("sound_datablocks", -1)) != 0
        or int(blend.get("movie_datablocks", -1)) != 0
        or external.get("required") is not True
        or external.get("packed") is not False
    ):
        raise ValueError("Approved scene sidecar violates the external-source boundary")
    dimensions = external.get("dimensions")
    if dimensions != [640, 640]:
        raise ValueError("Approved scene requires a registered 640 by 640 portrait sequence")
    return {
        "path": blend_path,
        "sha256": actual_hash,
        "sidecar_path": sidecar_path,
        "sidecar_sha256": sha256_file(sidecar_path),
        "name": EXPECTED_SCENE_NAME[style],
        "camera": "PortraitCamera",
        "sequence_dimensions": dimensions,
        "sidecar_render": render,
    }


def validate_timeline(
    path: Path,
    declared_file_hash: Any,
    declared_audio_hash: Any,
    measured_audio_hash: str,
    fps: int,
    frame_count: int,
) -> dict[str, Any]:
    file_hash = assert_hash(path, declared_file_hash, "control timeline")
    payload = load_json_object(path, "control timeline")
    if declared_audio_hash != measured_audio_hash:
        raise ValueError("Control timeline contract does not match the selected narration")
    if payload.get("audio_sha256") != measured_audio_hash:
        raise ValueError("Control timeline internal audio_sha256 does not match the selected narration")
    semantic_hash = canonical_payload_sha256(payload, "control_timeline_sha256")
    declared_semantic_hash = payload.get("control_timeline_sha256")
    if not isinstance(declared_semantic_hash, str) or not SHA256_RE.fullmatch(declared_semantic_hash):
        raise ValueError("Control timeline has no valid semantic SHA-256")
    if declared_semantic_hash != semantic_hash:
        raise ValueError("Control timeline semantic SHA-256 does not match its canonical payload")
    try:
        duration = float(payload["duration"])
    except (KeyError, TypeError, ValueError) as error:
        raise ValueError("Control timeline duration must be numeric") from error
    if not math.isfinite(duration) or duration <= 0:
        raise ValueError("Control timeline duration must be finite and positive")
    expected_frames = math.ceil(duration * fps)
    if expected_frames != frame_count:
        raise ValueError(
            f"Scene frame count {frame_count} does not match timeline duration ({expected_frames})"
        )
    return {
        "path": path,
        "file_sha256": file_hash,
        "semantic_sha256": semantic_hash,
        "audio_sha256": measured_audio_hash,
        "duration": duration,
    }


def validate_job(job: dict[str, Any], requested_output: Path, repo: Path) -> dict[str, Any]:
    job_id = job.get("job_id")
    if not isinstance(job_id, str) or not JOB_ID_RE.fullmatch(job_id):
        raise ValueError("Render job has no valid opaque job_id")
    privacy = require_object(job, "privacy")
    expected_privacy = {
        "network_disabled": True,
        "upload_artifacts": False,
        "source_mount_read_only": True,
    }
    if any(privacy.get(key) is not value for key, value in expected_privacy.items()):
        raise ValueError("Render job privacy assertions are incomplete")

    character_id = job.get("character_id")
    if not isinstance(character_id, str) or not CHARACTER_ID_RE.fullmatch(character_id):
        raise ValueError("Render job has no valid character_id")
    sys.path.insert(0, str(repo))
    from engine.character_package import (  # noqa: PLC0415
        CharacterPackageError,
        load_character_package,
    )

    try:
        character_package = load_character_package(repo / "characters", character_id)
    except CharacterPackageError as error:
        raise ValueError(f"Cannot load isolated character package {character_id!r}") from error

    style_profile = load_style_profile(repo, job.get("style_profile"), job.get("render"))
    style = style_profile["style"]
    output_contract = require_object(job, "output")
    output = canonical_output_path(output_contract.get("directory"), requested_output)
    supported_output = {
        "frame_format": "PNG",
        "container": "MOV",
        "video_codec": "H264",
        "audio_mode": "exact_packets",
    }
    for key, expected in supported_output.items():
        if output_contract.get(key) != expected:
            raise ValueError(f"This adapter requires output.{key}={expected}")
    if output.exists() and any(output.iterdir()):
        raise FileExistsError("Refusing to reuse a non-empty isolated output directory")
    output.mkdir(parents=True, exist_ok=True)

    scene_job = require_object(job, "scene")
    scene_contract = load_scene_contract(
        repo,
        style,
        scene_job.get("blend_file"),
        scene_job.get("camera"),
    )
    try:
        fps = int(scene_job.get("fps", 0))
        frame_start = int(scene_job.get("frame_start", -1))
        frame_end = int(scene_job.get("frame_end", -1))
    except (TypeError, ValueError) as error:
        raise ValueError("Invalid render job frame range or frame rate") from error
    if fps != style_profile["fps"] or frame_start != 1 or frame_end < frame_start:
        raise ValueError("Approved portrait scenes require style fps and a one-based frame range")
    frame_count = frame_end - frame_start + 1
    resolution = require_object(scene_job, "resolution")
    try:
        width = int(resolution.get("width", 0))
        height = int(resolution.get("height", 0))
        percentage = int(resolution.get("percentage", 0))
    except (TypeError, ValueError) as error:
        raise ValueError("Invalid render resolution") from error
    if width != height or width < 256 or width % 2 or percentage != 100:
        raise ValueError("The portrait-card proof requires an even square resolution and 100 percent scale")
    sidecar_render = scene_contract["sidecar_render"]
    if (
        int(sidecar_render.get("fps", -1)) != fps
        or int(sidecar_render.get("samples", -1)) != style_profile["samples"]
        or sidecar_render.get("motion_blur") is not style_profile["motion_blur"]
    ):
        raise ValueError("Approved scene sidecar conflicts with the selected style render block")

    assets = job.get("private_inputs")
    if not isinstance(assets, list) or not assets:
        raise ValueError("Render job private_inputs must be a non-empty array")
    resolved_assets: dict[str, dict[str, Any]] = {}
    for item in assets:
        if not isinstance(item, dict) or item.get("immutable") is not True:
            raise ValueError("Every private input must be an immutable object")
        asset_id = item.get("asset_id")
        if (
            not isinstance(asset_id, str)
            or not ASSET_ID_RE.fullmatch(asset_id)
            or asset_id in resolved_assets
        ):
            raise ValueError("Private input IDs must be unique strings")
        path = assert_private_path(item.get("mount_path"))
        actual_hash = assert_hash(path, item.get("sha256"), f"private asset {asset_id}")
        resolved_assets[asset_id] = {**item, "path": path, "actual_sha256": actual_hash}

    audio_candidates = [item for item in resolved_assets.values() if item.get("role") == "audio_clock"]
    atlas_candidates = [
        item
        for item in resolved_assets.values()
        if item.get("role") in {"identity_reference", "expression_reference"}
    ]
    if len(audio_candidates) != 1 or len(atlas_candidates) != 1:
        raise ValueError("Render job must select exactly one audio clock and one expression reference")
    audio = audio_candidates[0]
    if atlas_candidates[0]["asset_id"] != character_package.manifest["assets"]["expression_atlas"]:
        raise ValueError("Expression reference is not owned by the selected character package")
    timeline_job = require_object(job, "control_timeline")
    timeline_path = assert_private_path(timeline_job.get("mount_path"))
    timeline = validate_timeline(
        timeline_path,
        timeline_job.get("sha256"),
        timeline_job.get("audio_clock_sha256"),
        audio["actual_sha256"],
        fps,
        frame_count,
    )

    return {
        "job_id": job_id,
        "character_id": character_id,
        "character_package_sha256": character_package.package_hash,
        "style": style,
        "fps": fps,
        "frame_start": frame_start,
        "frame_end": frame_end,
        "frame_count": frame_count,
        "resolution": width,
        "style_profile": style_profile,
        "scene": scene_contract,
        "audio": audio,
        "atlas": atlas_candidates[0],
        "timeline": timeline,
        "resolved_assets": resolved_assets,
        "privacy": privacy,
        "output": output,
    }


def assert_external_source_boundary(bpy: Any) -> None:
    packed = [image.name for image in bpy.data.images if image.packed_file is not None]
    if packed or len(bpy.data.sounds) or len(bpy.data.movieclips):
        raise ValueError("Opened scene violates the external-source boundary")


def open_and_render_approved_scene(context: dict[str, Any], sequence_dir: Path) -> Path:
    try:
        import bpy  # type: ignore
    except ImportError as error:
        raise RuntimeError("render_job.py must execute inside Blender") from error

    # This is the in-process equivalent of Blender's --disable-autoexec flag.
    # ``use_scripts=False`` is also passed explicitly so the checked-in file can
    # never enable embedded Python merely because the worker preference changed.
    bpy.context.preferences.filepaths.use_scripts_auto_execute = False
    bpy.ops.wm.open_mainfile(
        filepath=str(context["scene"]["path"]),
        load_ui=False,
        use_scripts=False,
    )
    bpy.context.preferences.filepaths.use_scripts_auto_execute = False
    if bpy.app.autoexec_fail:
        raise ValueError("Approved scene requested prohibited embedded auto-execution")
    assert_external_source_boundary(bpy)

    expected_scene_name = context["scene"]["name"]
    if len(bpy.data.scenes) != 1 or bpy.context.scene.name != expected_scene_name:
        raise ValueError("Opened .blend does not contain the expected approved scene")
    scene = bpy.context.scene
    camera_name = context["scene"]["camera"]
    camera = bpy.data.objects.get(camera_name)
    if camera is None or camera.type != "CAMERA" or scene.camera != camera:
        raise ValueError("Opened .blend does not bind the expected active camera")

    image = bpy.data.images.get(SEQUENCE_IMAGE_NAME)
    if image is None or image.source != "SEQUENCE" or image.packed_file is not None:
        raise ValueError("Opened .blend has no valid external portrait sequence")
    first_frame = (sequence_dir / "frame_000001.png").resolve(strict=True)
    image.filepath = str(first_frame)
    image.source = "SEQUENCE"
    image.reload()
    if list(image.size) != context["scene"]["sequence_dimensions"] or image.packed_file is not None:
        raise ValueError("Derived portrait sequence has unexpected dimensions or packing")

    image_users = 0
    for material in bpy.data.materials:
        if not material.use_nodes or material.node_tree is None:
            continue
        for node in material.node_tree.nodes:
            if node.type != "TEX_IMAGE" or node.image != image:
                continue
            node.image_user.frame_start = context["frame_start"]
            node.image_user.frame_offset = 0
            node.image_user.frame_duration = context["frame_count"]
            node.image_user.use_auto_refresh = True
            node.image_user.use_cyclic = False
            image_users += 1
    if image_users < 1:
        raise ValueError("Approved scene does not consume the external portrait sequence")

    style = context["style_profile"]
    scene.frame_start = context["frame_start"]
    scene.frame_end = context["frame_end"]
    scene.render.engine = style["runtime_engine"]
    scene.render.resolution_x = context["resolution"]
    scene.render.resolution_y = context["resolution"]
    scene.render.resolution_percentage = 100
    scene.render.fps = context["fps"]
    scene.render.fps_base = 1.0
    scene.render.film_transparent = style["transparent"]
    scene.render.image_settings.file_format = "PNG"
    scene.render.image_settings.color_mode = "RGB"
    scene.render.image_settings.color_depth = "8"
    scene.render.use_file_extension = True
    scene.render.use_overwrite = False
    if hasattr(scene, "eevee") and hasattr(scene.eevee, "taa_render_samples"):
        scene.eevee.taa_render_samples = style["samples"]
    else:
        raise ValueError("Blender runtime cannot apply the approved Eevee sample count")
    if not hasattr(scene.render, "use_motion_blur"):
        raise ValueError("Blender runtime cannot apply the approved motion-blur setting")
    scene.render.use_motion_blur = style["motion_blur"]
    if style["motion_blur"]:
        if not hasattr(scene.render, "motion_blur_shutter"):
            raise ValueError("Blender runtime cannot apply the approved motion-blur shutter")
        scene.render.motion_blur_shutter = style["motion_blur_shutter"]
    scene.view_settings.view_transform = style["view_transform"]
    scene.view_settings.look = style["look"]

    output = context["output"]
    frames_dir = output / "frames"
    scene_dir = output / "scene"
    frames_dir.mkdir(parents=True, exist_ok=False)
    scene_dir.mkdir(parents=True, exist_ok=False)
    scene.render.filepath = str(frames_dir / "frame_")
    scene.frame_set(context["frame_start"])
    assert_external_source_boundary(bpy)
    generated_blend = scene_dir / f"portrait-{context['style'].replace('_', '-')}.blend"
    bpy.ops.wm.save_as_mainfile(
        filepath=str(generated_blend),
        check_existing=False,
        compress=True,
        relative_remap=False,
    )
    assert_external_source_boundary(bpy)
    bpy.ops.render.render(animation=True, write_still=True, scene=scene.name)
    assert_external_source_boundary(bpy)

    expected_frames = [
        frames_dir / f"frame_{frame:04d}.png"
        for frame in range(context["frame_start"], context["frame_end"] + 1)
    ]
    if not all(path.is_file() for path in expected_frames):
        raise RuntimeError("Blender did not produce the complete declared frame range")
    actual_pngs = sorted(frames_dir.glob("*.png"))
    if actual_pngs != expected_frames:
        raise RuntimeError("Blender output contains an unexpected frame set")
    return generated_blend


def check_record(name: str, passed: bool, measured: Any, expected: str) -> dict[str, Any]:
    return {"name": name, "passed": bool(passed), "measured": measured, "expected": expected}


def validate_media(
    source_evidence: dict[str, Any],
    output_evidence: dict[str, Any],
    context: dict[str, Any],
) -> dict[str, Any]:
    source_audio = source_evidence.get("audio", {})
    output_audio = output_evidence.get("audio", {})
    video = output_evidence.get("video", {})
    video_start = float(video.get("start", math.inf))
    audio_start = float(output_audio.get("start", -math.inf))
    video_duration = float(video.get("duration", math.inf))
    audio_duration = float(output_audio.get("duration", -math.inf))
    start_delta = abs(video_start - audio_start)
    duration_delta = abs(video_duration - audio_duration)
    checks = [
        check_record(
            "media contract",
            video.get("width") == context["resolution"]
            and video.get("height") == context["resolution"]
            and int(video.get("frame_count", -1)) == context["frame_count"]
            and math.isclose(float(video.get("fps", 0.0)), context["fps"], abs_tol=1e-9),
            {
                "width": video.get("width"),
                "height": video.get("height"),
                "fps": video.get("fps"),
                "frame_count": video.get("frame_count"),
            },
            "declared square resolution, fps, and frame count",
        ),
        check_record(
            "exactly one audio and video stream",
            output_evidence.get("audio_stream_count") == 1
            and output_evidence.get("video_stream_count") == 1,
            {
                "audio": output_evidence.get("audio_stream_count"),
                "video": output_evidence.get("video_stream_count"),
            },
            "one audio and one video stream",
        ),
        check_record(
            "declared media codecs",
            video.get("codec") == "h264"
            and output_audio.get("codec") == source_audio.get("codec"),
            {
                "video": video.get("codec"),
                "audio": output_audio.get("codec"),
            },
            "H.264 video and source audio codec",
        ),
        check_record(
            "zero black frames",
            output_evidence.get("black_frames") == 0,
            output_evidence.get("black_frames"),
            "0",
        ),
        check_record(
            "A/V start alignment",
            start_delta <= AV_START_TOLERANCE_SECONDS,
            start_delta,
            f"<= {AV_START_TOLERANCE_SECONDS:.3f} seconds",
        ),
        check_record(
            "A/V duration alignment",
            duration_delta <= 1.0 / context["fps"],
            duration_delta,
            "<= one video frame",
        ),
        check_record(
            "encoded audio packet identity",
            output_evidence.get("packet_sha256") == source_evidence.get("packet_sha256"),
            output_evidence.get("packet_sha256") == source_evidence.get("packet_sha256"),
            "true",
        ),
        check_record(
            "decoded PCM identity",
            output_evidence.get("decoded_pcm_sha256")
            == source_evidence.get("decoded_pcm_sha256")
            and output_evidence.get("decoded_pcm_frames")
            == source_evidence.get("decoded_pcm_frames"),
            {
                "same_hash": output_evidence.get("decoded_pcm_sha256")
                == source_evidence.get("decoded_pcm_sha256"),
                "same_frame_count": output_evidence.get("decoded_pcm_frames")
                == source_evidence.get("decoded_pcm_frames"),
            },
            "same canonical native-layout signed-16 PCM and frame count",
        ),
        check_record(
            "source audio layout preserved",
            output_audio.get("sample_rate") == source_audio.get("sample_rate")
            and output_audio.get("channels") == source_audio.get("channels"),
            {
                "sample_rate": output_audio.get("sample_rate"),
                "channels": output_audio.get("channels"),
            },
            "source sample rate and channel count",
        ),
    ]
    return {
        "schema_version": 1,
        "job_id": context["job_id"],
        "style": context["style"],
        "passed": all(check["passed"] for check in checks),
        "checks": checks,
        "evidence": {
            "black_frames": output_evidence.get("black_frames"),
            "av_start_delta_seconds": start_delta,
            "av_duration_delta_seconds": duration_delta,
            "decoded_pcm_frames": output_evidence.get("decoded_pcm_frames"),
        },
    }


def write_json(path: Path, payload: dict[str, Any]) -> None:
    temporary = path.with_name(f".{path.name}.tmp")
    temporary.write_text(json.dumps(payload, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    os.replace(temporary, path)


def main() -> int:
    args = parse_args()
    repo = Path(__file__).resolve().parents[2]
    job = load_job(args.job.resolve(strict=True))
    context = validate_job(job, args.output, repo)
    output = context["output"]

    python = find_binary("python3", [Path("/usr/bin/python3")])
    ffmpeg = find_binary("ffmpeg")
    sequence_dir = output / "sequence"
    run_redacted(
        [
            python,
            str(repo / "pipeline" / "build_portrait_sequence.py"),
            "--atlas",
            str(context["atlas"]["path"]),
            "--timeline",
            str(context["timeline"]["path"]),
            "--style",
            context["style"],
            "--characters-root",
            str(repo / "characters"),
            "--character",
            context["character_id"],
            "--output-dir",
            str(sequence_dir),
            "--fps",
            str(context["fps"]),
            "--expected-atlas-sha256",
            context["atlas"]["actual_sha256"],
            "--expected-timeline-sha256",
            context["timeline"]["file_sha256"],
        ],
        repo,
        "Portrait-sequence generation",
    )
    sequence_manifest = load_json_object(sequence_dir / "sequence.render.json", "sequence manifest")
    sequence_inputs = sequence_manifest.get("inputs")
    sequence_control = sequence_inputs.get("control_timeline", {}) if isinstance(sequence_inputs, dict) else {}
    sequence_record = sequence_manifest.get("sequence")
    sequence_motion = sequence_manifest.get("motion")
    if (
        not isinstance(sequence_record, dict)
        or not isinstance(sequence_motion, dict)
        or sequence_manifest.get("style") != context["style"]
        or sequence_manifest.get("character", {}).get("id") != context["character_id"]
        or sequence_manifest.get("character", {}).get("package_sha256")
        != context["character_package_sha256"]
        or sequence_record.get("frame_count") != context["frame_count"]
        or sequence_motion.get("control_hz")
        != context["style_profile"]["control_evaluation_hz"]
        or sequence_control.get("file_sha256") != context["timeline"]["file_sha256"]
        or sequence_control.get("semantic_sha256") != context["timeline"]["semantic_sha256"]
        or sequence_control.get("audio_sha256") != context["audio"]["actual_sha256"]
    ):
        raise ValueError("Derived portrait sequence is not bound to the approved control/audio contract")

    generated_blend = open_and_render_approved_scene(context, sequence_dir)
    media = output / f"portrait-{context['style'].replace('_', '-')}.mov"
    run_redacted(
        [
            ffmpeg,
            "-hide_banner",
            "-loglevel",
            "error",
            "-framerate",
            str(context["fps"]),
            "-start_number",
            str(context["frame_start"]),
            "-i",
            str(output / "frames" / "frame_%04d.png"),
            "-i",
            str(context["audio"]["path"]),
            "-map",
            "0:v:0",
            "-map",
            "1:a:0",
            "-frames:v",
            str(context["frame_count"]),
            "-c:v",
            "libx264",
            "-preset",
            "medium",
            "-crf",
            "14",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "copy",
            "-movflags",
            "+faststart",
            "-f",
            "mov",
            str(media),
        ],
        repo,
        "Exact-packet MOV encoding",
    )

    sys.path.insert(0, str(repo))
    from pipeline.validate_proof import collect_media_evidence  # noqa: PLC0415

    try:
        source_evidence = collect_media_evidence(context["audio"]["path"], None, None, False)
        source_layout = source_evidence["audio"]
        output_evidence = collect_media_evidence(
            media,
            int(source_layout["sample_rate"]),
            int(source_layout["channels"]),
            True,
        )
    except Exception as error:
        raise RuntimeError("Local media evidence collection failed") from error
    validation = validate_media(source_evidence, output_evidence, context)
    write_json(output / "worker-validation.json", validation)
    if not validation["passed"]:
        raise RuntimeError("Worker media validation failed; inspect worker-validation.json locally")

    # Re-measure all immutable inputs and checked-in contracts after rendering.
    for asset_id, item in context["resolved_assets"].items():
        assert_hash(item["path"], item["actual_sha256"], f"private asset {asset_id}")
    assert_hash(
        context["timeline"]["path"],
        context["timeline"]["file_sha256"],
        "control timeline",
    )
    assert_hash(context["scene"]["path"], context["scene"]["sha256"], "approved scene")
    assert_hash(
        context["style_profile"]["path"],
        context["style_profile"]["sha256"],
        "style profile",
    )

    video = output_evidence["video"]
    manifest = {
        "schema_version": 1,
        "proof_id": context["job_id"],
        "style": context["style"],
        "character": {
            "id": context["character_id"],
            "package_sha256": context["character_package_sha256"],
        },
        "output": {"path": media.name, "sha256": sha256_file(media)},
        "control": {
            "sha256": context["timeline"]["file_sha256"],
            "semantic_sha256": context["timeline"]["semantic_sha256"],
            "audio_sha256": context["timeline"]["audio_sha256"],
        },
        "source_assets": {
            asset_id: item["actual_sha256"]
            for asset_id, item in context["resolved_assets"].items()
        },
        "media": {
            "width": int(video["width"]),
            "height": int(video["height"]),
            "fps": float(video["fps"]),
            "frame_count": int(video["frame_count"]),
        },
        "audio": {
            "source_asset_id": context["audio"]["asset_id"],
            "identity_mode": "packet",
            "packet_sha256": output_evidence["packet_sha256"],
            "decoded_pcm_sha256": output_evidence["decoded_pcm_sha256"],
        },
        "render_evidence": {
            "approved_scene_sha256": context["scene"]["sha256"],
            "approved_scene_name": context["scene"]["name"],
            "camera": context["scene"]["camera"],
            "style_profile_sha256": context["style_profile"]["sha256"],
            "generated_blend_sha256": sha256_file(generated_blend),
            "sequence_sha256": sequence_record["sequence_sha256"],
            "external_sequence_packed": False,
            "embedded_autoexec_enabled": False,
            "samples": context["style_profile"]["samples"],
            "runtime_engine": context["style_profile"]["runtime_engine"],
            "motion_blur": context["style_profile"]["motion_blur"],
            "black_frames": output_evidence["black_frames"],
            "av_start_delta_seconds": validation["evidence"]["av_start_delta_seconds"],
            "av_duration_delta_seconds": validation["evidence"]["av_duration_delta_seconds"],
        },
    }
    write_json(output / "render-manifest.json", manifest)
    print(
        json.dumps(
            {
                "job_id": context["job_id"],
                "style": context["style"],
                "character": context["character_id"],
                "status": "passed",
                "media": media.name,
                "frame_count": context["frame_count"],
            },
            sort_keys=True,
        )
    )
    return 0


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except Exception as error:  # Blender otherwise reports some Python errors with status 0.
        print(f"render_job.py: {error}", file=sys.stderr)
        sys.stderr.flush()
        os._exit(1)
