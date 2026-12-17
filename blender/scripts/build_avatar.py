#!/usr/bin/env python3
"""Build and optionally render the procedural Avatar avatar in Blender.

Run through Blender, not the system Python:

    blender --background --factory-startup --python blender/scripts/build_avatar.py -- \
      --style papier_mache --timeline /absolute/controls.json \
      --output-blend /absolute/avatar.blend --frames-dir /absolute/frames --render

The script never opens, embeds, or modifies the private reference images or
audio. It consumes only a derived control timeline and produces isolated style
assets. The character geometry deliberately preserves the supplied reference's
recognizable front-facing traits: warm rounded face, short brown bob and bangs,
large brown eyes, strong brows, gold hoops, and a dark turtleneck.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import math
import os
import sys
import traceback
from pathlib import Path
from typing import Any, Iterable

import bpy
from mathutils import Vector


STYLE_NAMES = ("papier_mache", "smooth")
CONTROL_SCHEMA_VERSION = 1
RIG_VERSION = "0.1.0"


def parse_args() -> argparse.Namespace:
    argv = sys.argv[sys.argv.index("--") + 1 :] if "--" in sys.argv else []
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--style", choices=STYLE_NAMES, required=True)
    parser.add_argument("--timeline", type=Path, required=True)
    parser.add_argument("--output-blend", type=Path, required=True)
    parser.add_argument("--frames-dir", type=Path, required=True)
    parser.add_argument("--manifest", type=Path, required=True)
    parser.add_argument("--resolution", type=int, default=720)
    parser.add_argument("--fps", type=int, default=30)
    parser.add_argument("--lead-ms", type=float, default=70.0)
    parser.add_argument("--frame-limit", type=int, default=0)
    parser.add_argument("--render", action="store_true")
    args = parser.parse_args(argv)
    if args.resolution < 256 or args.resolution % 2:
        parser.error("--resolution must be an even integer >= 256")
    if args.fps <= 0:
        parser.error("--fps must be positive")
    if args.lead_ms < 0 or not math.isfinite(args.lead_ms):
        parser.error("--lead-ms must be finite and non-negative")
    if not args.timeline.is_file():
        parser.error(f"Timeline does not exist: {args.timeline}")
    return args


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as source:
        for chunk in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def clamp(value: float, low: float = 0.0, high: float = 1.0) -> float:
    return max(low, min(high, float(value)))


def srgb(hex_color: str) -> tuple[float, float, float, float]:
    value = hex_color.removeprefix("#")
    if len(value) != 6:
        raise ValueError(f"Expected six-digit RGB hex, received {hex_color!r}")

    def linear(channel: int) -> float:
        encoded = int(value[channel : channel + 2], 16) / 255.0
        return encoded / 12.92 if encoded <= 0.04045 else ((encoded + 0.055) / 1.055) ** 2.4

    return linear(0), linear(2), linear(4), 1.0


def reset_scene() -> None:
    bpy.ops.object.select_all(action="SELECT")
    bpy.ops.object.delete(use_global=False)
    for collection in (
        bpy.data.meshes,
        bpy.data.curves,
        bpy.data.materials,
        bpy.data.cameras,
        bpy.data.lights,
    ):
        # Data blocks without users are safe to remove and keep reruns clean.
        for block in list(collection):
            if block.users == 0:
                collection.remove(block)


def principled_input(node: bpy.types.Node, name: str) -> bpy.types.NodeSocket | None:
    return node.inputs.get(name)


def make_material(
    name: str,
    color: str,
    style: str,
    *,
    roughness: float,
    metallic: float = 0.0,
    paper_bump: float = 0.16,
) -> bpy.types.Material:
    material = bpy.data.materials.new(name)
    material.use_nodes = True
    nodes = material.node_tree.nodes
    links = material.node_tree.links
    nodes.clear()

    output = nodes.new("ShaderNodeOutputMaterial")
    shader = nodes.new("ShaderNodeBsdfPrincipled")
    shader.location = (120, 0)
    output.location = (430, 0)
    base = principled_input(shader, "Base Color")
    if base is not None:
        base.default_value = srgb(color)
    rough = principled_input(shader, "Roughness")
    if rough is not None:
        rough.default_value = roughness
    metal = principled_input(shader, "Metallic")
    if metal is not None:
        metal.default_value = metallic
    links.new(shader.outputs["BSDF"], output.inputs["Surface"])

    if style == "papier_mache" and paper_bump > 0.0:
        noise = nodes.new("ShaderNodeTexNoise")
        noise.location = (-520, -110)
        noise.inputs["Scale"].default_value = 52.0
        noise.inputs["Detail"].default_value = 3.2
        noise.inputs["Roughness"].default_value = 0.78
        bump = nodes.new("ShaderNodeBump")
        bump.location = (-120, -120)
        bump.inputs["Strength"].default_value = paper_bump
        bump.inputs["Distance"].default_value = 0.055
        links.new(noise.outputs["Fac"], bump.inputs["Height"])
        normal = principled_input(shader, "Normal")
        if normal is not None:
            links.new(bump.outputs["Normal"], normal)

    return material


def apply_material(obj: bpy.types.Object, material: bpy.types.Material) -> None:
    if not obj.data or not hasattr(obj.data, "materials"):
        return
    obj.data.materials.clear()
    obj.data.materials.append(material)


def shade_smooth(obj: bpy.types.Object) -> None:
    if obj.type == "MESH":
        for polygon in obj.data.polygons:
            polygon.use_smooth = True


def add_uv_sphere(
    name: str,
    location: tuple[float, float, float],
    scale: tuple[float, float, float],
    material: bpy.types.Material,
    parent: bpy.types.Object | None,
    style: str,
) -> bpy.types.Object:
    segments = 32 if style == "papier_mache" else 64
    rings = 16 if style == "papier_mache" else 32
    bpy.ops.mesh.primitive_uv_sphere_add(
        segments=segments,
        ring_count=rings,
        location=location,
    )
    obj = bpy.context.object
    obj.name = name
    obj.scale = scale
    obj.parent = parent
    apply_material(obj, material)
    shade_smooth(obj)
    return obj


def add_cylinder(
    name: str,
    location: tuple[float, float, float],
    radius: float,
    depth: float,
    scale: tuple[float, float, float],
    material: bpy.types.Material,
    parent: bpy.types.Object | None,
) -> bpy.types.Object:
    bpy.ops.mesh.primitive_cylinder_add(vertices=48, radius=radius, depth=depth, location=location)
    obj = bpy.context.object
    obj.name = name
    obj.scale = scale
    obj.parent = parent
    apply_material(obj, material)
    shade_smooth(obj)
    return obj


def add_torus(
    name: str,
    location: tuple[float, float, float],
    material: bpy.types.Material,
    parent: bpy.types.Object | None,
) -> bpy.types.Object:
    bpy.ops.mesh.primitive_torus_add(
        major_radius=0.29,
        minor_radius=0.055,
        major_segments=48,
        minor_segments=12,
        location=location,
        rotation=(math.pi / 2.0, 0.0, 0.0),
    )
    obj = bpy.context.object
    obj.name = name
    obj.parent = parent
    apply_material(obj, material)
    shade_smooth(obj)
    return obj


def add_curve(
    name: str,
    points: Iterable[tuple[float, float, float]],
    bevel: float,
    material: bpy.types.Material,
    parent: bpy.types.Object | None,
    location: tuple[float, float, float] = (0.0, 0.0, 0.0),
) -> bpy.types.Object:
    curve = bpy.data.curves.new(name=f"{name}Curve", type="CURVE")
    curve.dimensions = "3D"
    curve.resolution_u = 16
    curve.bevel_depth = bevel
    curve.bevel_resolution = 4
    spline = curve.splines.new("BEZIER")
    point_list = list(points)
    spline.bezier_points.add(len(point_list) - 1)
    for point, coordinate in zip(spline.bezier_points, point_list):
        point.co = coordinate
        point.handle_left_type = "AUTO"
        point.handle_right_type = "AUTO"
    obj = bpy.data.objects.new(name, curve)
    bpy.context.collection.objects.link(obj)
    obj.parent = parent
    obj.location = location
    apply_material(obj, material)
    return obj


def add_area_light(
    name: str,
    location: tuple[float, float, float],
    energy: float,
    size: float,
    target: Vector,
) -> bpy.types.Object:
    light_data = bpy.data.lights.new(name=name, type="AREA")
    light_data.energy = energy
    light_data.shape = "DISK"
    light_data.size = size
    light = bpy.data.objects.new(name, light_data)
    bpy.context.collection.objects.link(light)
    light.location = location
    light.rotation_euler = (target - light.location).to_track_quat("-Z", "Y").to_euler()
    return light


def add_camera(target: Vector) -> bpy.types.Object:
    data = bpy.data.cameras.new("PortraitCamera")
    camera = bpy.data.objects.new("PortraitCamera", data)
    bpy.context.collection.objects.link(camera)
    camera.location = (0.0, -14.0, 2.15)
    camera.rotation_euler = (target - camera.location).to_track_quat("-Z", "Y").to_euler()
    data.type = "ORTHO"
    data.ortho_scale = 9.2
    data.lens = 52
    bpy.context.scene.camera = camera
    return camera


def build_scene(style: str) -> dict[str, Any]:
    reset_scene()
    scene = bpy.context.scene
    scene.render.engine = "BLENDER_EEVEE"
    scene.render.film_transparent = False

    palette = {
        "skin": "#D89A67",
        "skin_shadow": "#B76F45",
        "blush": "#B86555",
        "hair": "#2C180F",
        "hair_light": "#5A3422",
        "brow": "#24130D",
        "eye_white": "#F5EDE0",
        "iris": "#5B2D12",
        "pupil": "#100905",
        "lip": "#A9534E",
        "mouth": "#3A1517",
        "tongue": "#B9585C",
        "teeth": "#F8F1E3",
        "gold": "#C58B2B",
        "cloth": "#171310",
        "paper_bg": "#B99B78",
        "smooth_bg": "#D8CABB",
    }
    matte = 0.88 if style == "papier_mache" else 0.42
    materials = {
        "skin": make_material("Skin", palette["skin"], style, roughness=matte, paper_bump=0.17),
        "skin_shadow": make_material(
            "SkinShadow", palette["skin_shadow"], style, roughness=matte, paper_bump=0.17
        ),
        "blush": make_material("Blush", palette["blush"], style, roughness=0.75, paper_bump=0.08),
        "hair": make_material("Hair", palette["hair"], style, roughness=0.82 if style == "papier_mache" else 0.32),
        "hair_light": make_material(
            "HairLight", palette["hair_light"], style, roughness=0.8 if style == "papier_mache" else 0.34
        ),
        "brow": make_material("Brow", palette["brow"], style, roughness=0.82, paper_bump=0.08),
        "eye_white": make_material(
            "EyeWhite", palette["eye_white"], style, roughness=0.52 if style == "papier_mache" else 0.2, paper_bump=0.04
        ),
        "iris": make_material("Iris", palette["iris"], style, roughness=0.34, paper_bump=0.03),
        "pupil": make_material("Pupil", palette["pupil"], style, roughness=0.28, paper_bump=0.0),
        "lip": make_material("Lip", palette["lip"], style, roughness=0.68 if style == "papier_mache" else 0.3),
        "mouth": make_material("Mouth", palette["mouth"], style, roughness=0.72, paper_bump=0.02),
        "tongue": make_material("Tongue", palette["tongue"], style, roughness=0.55, paper_bump=0.03),
        "teeth": make_material("Teeth", palette["teeth"], style, roughness=0.45, paper_bump=0.02),
        "gold": make_material(
            "Gold", palette["gold"], style, roughness=0.56 if style == "papier_mache" else 0.2, metallic=0.86
        ),
        "cloth": make_material("Cloth", palette["cloth"], style, roughness=0.92, paper_bump=0.2),
        "background": make_material(
            "Background",
            palette["paper_bg"] if style == "papier_mache" else palette["smooth_bg"],
            style,
            roughness=0.96 if style == "papier_mache" else 0.72,
            paper_bump=0.22 if style == "papier_mache" else 0.0,
        ),
    }

    rig = bpy.data.objects.new("HeadRig", None)
    rig.empty_display_type = "PLAIN_AXES"
    bpy.context.collection.objects.link(rig)
    body_rig = bpy.data.objects.new("BodyRig", None)
    bpy.context.collection.objects.link(body_rig)

    # Back-to-front layering is along negative Y because the camera looks from -Y.
    add_uv_sphere("HairBack", (0.0, 0.34, 2.52), (2.38, 1.62, 2.68), materials["hair"], rig, style)
    add_uv_sphere("Face", (0.0, -0.03, 2.30), (2.14, 1.55, 2.38), materials["skin"], rig, style)
    add_uv_sphere("LeftHairSide", (-1.84, -0.18, 1.72), (0.72, 0.73, 1.65), materials["hair"], rig, style)
    add_uv_sphere("RightHairSide", (1.84, -0.18, 1.72), (0.72, 0.73, 1.65), materials["hair"], rig, style)
    add_uv_sphere("LeftHairCurl", (-1.58, -0.78, 0.77), (0.62, 0.42, 0.70), materials["hair_light"], rig, style)
    add_uv_sphere("RightHairCurl", (1.58, -0.78, 0.77), (0.62, 0.42, 0.70), materials["hair_light"], rig, style)

    bangs = [
        ("LeftBang", (-1.03, -1.44, 4.14), (0.76, 0.18, 0.70), -0.54),
        ("CenterBang", (-0.30, -1.57, 4.22), (0.48, 0.15, 0.77), -0.20),
        ("RightBang", (0.38, -1.52, 4.18), (0.54, 0.16, 0.72), 0.38),
        ("RightSweep", (1.02, -1.39, 4.04), (0.64, 0.17, 0.62), 0.58),
    ]
    for name, location, scale, rotation in bangs:
        bang = add_uv_sphere(name, location, scale, materials["hair_light"], rig, style)
        bang.rotation_euler[1] = rotation

    add_uv_sphere("LeftEar", (-2.04, -0.68, 2.15), (0.38, 0.22, 0.56), materials["skin_shadow"], rig, style)
    add_uv_sphere("RightEar", (2.04, -0.68, 2.15), (0.38, 0.22, 0.56), materials["skin_shadow"], rig, style)
    add_torus("LeftHoop", (-2.12, -1.02, 1.48), materials["gold"], rig)
    add_torus("RightHoop", (2.12, -1.02, 1.48), materials["gold"], rig)

    eye_objects: list[bpy.types.Object] = []
    iris_objects: list[bpy.types.Object] = []
    gaze_objects: list[bpy.types.Object] = []
    for side, x in (("Left", -0.78), ("Right", 0.78)):
        eye = add_uv_sphere(f"{side}Eye", (x, -1.48, 2.87), (0.58, 0.145, 0.49), materials["eye_white"], rig, style)
        iris = add_uv_sphere(f"{side}Iris", (x, -1.62, 2.84), (0.30, 0.075, 0.32), materials["iris"], rig, style)
        pupil = add_uv_sphere(f"{side}Pupil", (x, -1.69, 2.83), (0.16, 0.046, 0.20), materials["pupil"], rig, style)
        highlight = add_uv_sphere(
            f"{side}Highlight", (x - 0.062, -1.735, 2.94), (0.052, 0.022, 0.066), materials["teeth"], rig, style
        )
        eye_objects.append(eye)
        iris_objects.append(iris)
        gaze_objects.extend((iris, pupil, highlight))

    brows = [
        add_curve(
            "LeftBrow",
            ((-1.25, -1.72, 3.55), (-0.82, -1.82, 3.70), (-0.35, -1.73, 3.57)),
            0.064,
            materials["brow"],
            rig,
        ),
        add_curve(
            "RightBrow",
            ((0.35, -1.73, 3.57), (0.82, -1.82, 3.70), (1.25, -1.72, 3.55)),
            0.064,
            materials["brow"],
            rig,
        ),
    ]
    add_uv_sphere("Nose", (0.0, -1.61, 2.23), (0.22, 0.16, 0.31), materials["skin_shadow"], rig, style)

    # Small isolated freckles preserve the recognizable warm illustrated identity.
    for index, (x, z) in enumerate(
        ((-1.22, 2.10), (-1.05, 2.02), (-0.90, 2.10), (0.90, 2.10), (1.05, 2.02), (1.22, 2.10))
    ):
        add_uv_sphere(
            f"Freckle{index + 1}",
            (x, -1.555, z),
            (0.027, 0.014, 0.027),
            materials["blush"],
            rig,
            style,
        )

    mouth_center = 1.46
    mouth = add_uv_sphere("MouthCavity", (0.0, -1.60, mouth_center), (0.52, 0.12, 0.06), materials["mouth"], rig, style)
    teeth = add_uv_sphere("Teeth", (0.0, -1.70, mouth_center + 0.045), (0.40, 0.055, 0.015), materials["teeth"], rig, style)
    tongue = add_uv_sphere("Tongue", (0.0, -1.705, mouth_center - 0.035), (0.37, 0.052, 0.012), materials["tongue"], rig, style)
    upper_lip = add_curve(
        "UpperLip",
        ((-1.0, 0.0, 0.0), (-0.50, 0.0, 0.16), (0.0, 0.0, 0.055), (0.50, 0.0, 0.16), (1.0, 0.0, 0.0)),
        0.052,
        materials["lip"],
        rig,
        (0.0, -1.75, mouth_center + 0.035),
    )
    lower_lip = add_curve(
        "LowerLip",
        ((-1.0, 0.0, 0.0), (-0.50, 0.0, -0.12), (0.0, 0.0, -0.19), (0.50, 0.0, -0.12), (1.0, 0.0, 0.0)),
        0.048,
        materials["lip"],
        rig,
        (0.0, -1.755, mouth_center - 0.035),
    )

    neck = add_cylinder("Neck", (0.0, 0.05, -0.05), 0.72, 1.85, (1.0, 0.88, 1.0), materials["skin_shadow"], body_rig)
    torso = add_uv_sphere("Torso", (0.0, 0.40, -1.23), (2.65, 1.25, 1.50), materials["cloth"], body_rig, style)
    collar = add_cylinder("Turtleneck", (0.0, -0.18, -0.18), 0.95, 1.18, (1.0, 0.85, 1.0), materials["cloth"], body_rig)

    # Isolated set pieces: the background and floor are never parented to the character.
    bpy.ops.mesh.primitive_plane_add(size=2.0, location=(0.0, 3.2, 2.2), rotation=(math.pi / 2.0, 0.0, 0.0))
    background = bpy.context.object
    background.name = "IsolatedBackground"
    background.scale = (8.0, 8.0, 8.0)
    apply_material(background, materials["background"])

    bpy.ops.mesh.primitive_plane_add(size=20.0, location=(0.0, 0.4, -2.15))
    floor = bpy.context.object
    floor.name = "IsolatedFloor"
    apply_material(floor, materials["background"])

    target = Vector((0.0, 0.0, 1.45))
    camera = add_camera(target)
    add_area_light("KeyLight", (-4.5, -6.0, 7.0), 950.0 if style == "papier_mache" else 1100.0, 5.0, target)
    add_area_light("FillLight", (4.0, -4.0, 3.8), 520.0, 4.0, target)
    add_area_light("RimLight", (0.0, 2.2, 6.2), 720.0, 3.4, target)

    world = bpy.data.worlds.new("AvatarWorld") if not bpy.data.worlds else bpy.data.worlds[0]
    scene.world = world
    world.use_nodes = True
    background_node = world.node_tree.nodes.get("Background")
    if background_node:
        background_node.inputs["Color"].default_value = srgb("#5E4A38" if style == "papier_mache" else "#80766D")
        background_node.inputs["Strength"].default_value = 0.48 if style == "papier_mache" else 0.60

    return {
        "scene": scene,
        "rig": rig,
        "body_rig": body_rig,
        "camera": camera,
        "eyes": eye_objects,
        "irises": iris_objects,
        "gaze": gaze_objects,
        "brows": brows,
        "mouth": mouth,
        "teeth": teeth,
        "tongue": tongue,
        "upper_lip": upper_lip,
        "lower_lip": lower_lip,
        "torso": torso,
        "mouth_center": mouth_center,
    }


def authoritative_mouth_targets(event: dict[str, Any]) -> tuple[float, float, float]:
    """Return jaw, round, and wide from the stabilized categorical viseme.

    Some legacy timelines changed `viseme` during stabilization without
    recomputing the continuous round/wide fields. Treating the categorical
    result as authoritative prevents contradictory controls from reaching the
    Blender rig.
    """
    viseme = str(event.get("viseme", "closed"))
    intensity = clamp(event.get("intensity", 0.0))
    raw_jaw = clamp(event.get("jaw_open", intensity * 0.72))
    if viseme == "closed":
        return 0.015, 0.0, 0.0
    round_target = {
        "round_o": 0.78,
        "round_u": 1.0,
        "small": 0.24,
        "medium": 0.08,
        "wide": 0.0,
        "teeth": 0.0,
    }.get(viseme, 0.0)
    wide_target = {
        "wide": 1.0,
        "medium": 0.48,
        "teeth": 0.30,
        "small": 0.05,
        "round_o": 0.0,
        "round_u": 0.0,
    }.get(viseme, 0.0)
    jaw = {
        "small": max(0.16, raw_jaw * 0.65),
        "round_u": raw_jaw * 0.72,
        "round_o": max(0.42, raw_jaw),
        "teeth": min(raw_jaw, 0.42),
        "medium": raw_jaw,
        "wide": raw_jaw,
    }.get(viseme, raw_jaw)
    return jaw, round_target * (0.55 + 0.45 * intensity), wide_target * (0.55 + 0.45 * intensity)


def event_at(timeline: dict[str, Any], time_seconds: float) -> dict[str, Any]:
    events = timeline["events"]
    hz = float(timeline["animation_hz"])
    index = max(0, min(len(events) - 1, int(max(0.0, time_seconds) * hz)))
    return events[index]


def blink_value(timeline: dict[str, Any], time_seconds: float, style: str) -> float:
    duration = 0.16 if style == "smooth" else 0.20
    for center in timeline.get("blink_times", []):
        start = float(center) - duration / 2.0
        phase = (time_seconds - start) / duration
        if 0.0 <= phase <= 1.0:
            strength = math.sin(math.pi * phase) ** (1.55 if style == "smooth" else 0.8)
            return 1.0 if style == "papier_mache" and strength >= 0.34 else strength
    return 0.0


def insert_transform_key(obj: bpy.types.Object, frame: int) -> None:
    obj.keyframe_insert(data_path="location", frame=frame, group="Motion")
    obj.keyframe_insert(data_path="rotation_euler", frame=frame, group="Motion")
    obj.keyframe_insert(data_path="scale", frame=frame, group="Motion")


def animate_character(
    parts: dict[str, Any],
    timeline: dict[str, Any],
    style: str,
    fps: int,
    frame_count: int,
    lead_ms: float,
) -> None:
    scene: bpy.types.Scene = parts["scene"]
    scene.frame_start = 1
    scene.frame_end = frame_count
    scene.render.fps = fps
    cadence = 3 if style == "papier_mache" else 1
    smooth_state = {"jaw": 0.0, "round": 0.0, "wide": 0.0, "intensity": 0.0}

    eye_base_scales = {obj.name: obj.scale.copy() for obj in parts["eyes"] + parts["gaze"]}
    eye_base_locations = {obj.name: obj.location.copy() for obj in parts["gaze"]}
    brow_base_locations = {obj.name: obj.location.copy() for obj in parts["brows"]}

    frames = list(range(1, frame_count + 1, cadence))
    if frames[-1] != frame_count:
        frames.append(frame_count)

    for frame in frames:
        presentation_time = (frame - 1) / fps
        sampled_time = math.floor(presentation_time * 10.0) / 10.0 if style == "papier_mache" else presentation_time
        analysis_time = sampled_time + lead_ms / 1000.0
        event = event_at(timeline, analysis_time)
        target_jaw, target_round, target_wide = authoritative_mouth_targets(event)
        target_intensity = clamp(event.get("intensity", 0.0))
        if style == "smooth":
            for key, target in (
                ("jaw", target_jaw),
                ("round", target_round),
                ("wide", target_wide),
                ("intensity", target_intensity),
            ):
                coefficient = 0.42 if target > smooth_state[key] else 0.26
                smooth_state[key] += coefficient * (target - smooth_state[key])
        else:
            smooth_state.update(
                jaw=target_jaw,
                round=target_round,
                wide=target_wide,
                intensity=target_intensity,
            )

        jaw = clamp(smooth_state["jaw"])
        roundness = clamp(smooth_state["round"])
        wideness = clamp(smooth_state["wide"])
        intensity = clamp(smooth_state["intensity"])
        mouth_width = 0.48 + 0.22 * wideness - 0.13 * roundness
        mouth_open = 0.045 + 0.43 * jaw
        center = parts["mouth_center"]

        parts["mouth"].scale = (mouth_width, 0.12, mouth_open)
        parts["upper_lip"].scale = (mouth_width * 1.05, 1.0, 0.42 + 0.13 * roundness)
        parts["lower_lip"].scale = (mouth_width * 1.02, 1.0, 0.40 + 0.13 * roundness)
        parts["upper_lip"].location.z = center + 0.030 + mouth_open * 0.72
        parts["lower_lip"].location.z = center - 0.030 - mouth_open * 0.72
        parts["teeth"].scale = (mouth_width * 0.78, 0.052, max(0.006, mouth_open * 0.28))
        parts["teeth"].location.z = center + mouth_open * 0.24
        parts["tongue"].scale = (mouth_width * 0.72, 0.052, max(0.004, mouth_open * 0.19))
        parts["tongue"].location.z = center - mouth_open * 0.37

        blink = blink_value(timeline, analysis_time, style)
        eye_height = max(0.035, 1.0 - 0.94 * blink)
        for obj in parts["eyes"] + parts["gaze"]:
            base = eye_base_scales[obj.name]
            obj.scale = (base.x, base.y, base.z * eye_height)

        # Restrained gaze and asymmetry keep the smooth profile alive without
        # changing the character's front-facing identity.
        gaze_x = 0.018 * math.sin(presentation_time * 1.33 + 0.2)
        gaze_z = 0.012 * math.sin(presentation_time * 0.91 + 1.0)
        if style == "papier_mache":
            gaze_x = round(gaze_x / 0.012) * 0.012
            gaze_z = round(gaze_z / 0.012) * 0.012
        for obj in parts["gaze"]:
            base = eye_base_locations[obj.name]
            obj.location.x = base.x + gaze_x
            obj.location.z = base.z + gaze_z

        for index, brow in enumerate(parts["brows"]):
            base = brow_base_locations[brow.name]
            brow.location.z = base.z + 0.105 * intensity + (0.018 if index == 0 else -0.006) * math.sin(presentation_time * 1.1)

        settle = 0.025 * math.sin(presentation_time * 0.78 + 0.4)
        if style == "papier_mache":
            settle = round(settle / 0.010) * 0.010
        parts["rig"].location.x = 0.035 * math.sin(presentation_time * 0.63)
        parts["rig"].location.z = settle - 0.045 * intensity
        parts["rig"].rotation_euler[1] = 0.010 * math.sin(presentation_time * 0.57 + 0.8)
        parts["rig"].rotation_euler[2] = 0.012 * math.sin(presentation_time * 0.71)
        parts["body_rig"].scale.z = 1.0 + 0.008 * math.sin(presentation_time * 1.17)

        animated = [
            parts["mouth"],
            parts["upper_lip"],
            parts["lower_lip"],
            parts["teeth"],
            parts["tongue"],
            parts["rig"],
            parts["body_rig"],
            *parts["eyes"],
            *parts["gaze"],
            *parts["brows"],
        ]
        for obj in animated:
            insert_transform_key(obj, frame)

    interpolation = "CONSTANT" if style == "papier_mache" else "BEZIER"
    for obj in bpy.data.objects:
        animation = obj.animation_data
        action = animation.action if animation else None
        if not action:
            continue
        if hasattr(action, "fcurves"):
            curves = list(action.fcurves)
        else:
            # Blender 5.x stores F-curves in layered action channel bags.
            curves = []
            for layer in action.layers:
                for strip in layer.strips:
                    for channel_bag in getattr(strip, "channelbags", []):
                        curves.extend(channel_bag.fcurves)
        for curve in curves:
            for point in curve.keyframe_points:
                point.interpolation = interpolation
                if style == "smooth":
                    point.handle_left_type = "AUTO_CLAMPED"
                    point.handle_right_type = "AUTO_CLAMPED"


def configure_render(scene: bpy.types.Scene, style: str, frames_dir: Path, resolution: int) -> None:
    frames_dir.mkdir(parents=True, exist_ok=True)
    scene.render.resolution_x = resolution
    scene.render.resolution_y = resolution
    scene.render.resolution_percentage = 100
    scene.render.image_settings.file_format = "PNG"
    scene.render.image_settings.color_mode = "RGB"
    scene.render.image_settings.color_depth = "8"
    scene.render.image_settings.compression = 35
    scene.render.filepath = str(frames_dir / "frame_")
    scene.render.use_file_extension = True
    try:
        scene.view_settings.look = "AgX - Medium High Contrast" if style == "smooth" else "AgX - Medium Low Contrast"
    except TypeError:
        pass


def main() -> int:
    args = parse_args()
    timeline = json.loads(args.timeline.read_text(encoding="utf-8"))
    if not isinstance(timeline.get("events"), list) or not timeline["events"]:
        raise ValueError("Timeline must contain a non-empty events array")
    if int(timeline.get("schema_version", -1)) != CONTROL_SCHEMA_VERSION:
        raise ValueError(f"Unsupported timeline schema: {timeline.get('schema_version')}")
    duration = float(timeline["duration"])
    frame_count = math.ceil(duration * args.fps)
    if args.frame_limit > 0:
        frame_count = min(frame_count, args.frame_limit)

    parts = build_scene(args.style)
    animate_character(parts, timeline, args.style, args.fps, frame_count, args.lead_ms)
    configure_render(parts["scene"], args.style, args.frames_dir, args.resolution)

    args.output_blend.parent.mkdir(parents=True, exist_ok=True)
    bpy.ops.wm.save_as_mainfile(filepath=str(args.output_blend.resolve()))
    if args.render:
        bpy.ops.render.render(animation=True)
    # Save once more so render settings and animation remain in the deliverable blend.
    bpy.ops.wm.save_as_mainfile(filepath=str(args.output_blend.resolve()))

    manifest = {
        "schema_version": 1,
        "rig_version": RIG_VERSION,
        "style": args.style,
        "blender_version": bpy.app.version_string,
        "timeline": str(args.timeline.resolve()),
        "timeline_file_sha256": sha256_file(args.timeline),
        "control_timeline_sha256": timeline.get("control_timeline_sha256"),
        "output_blend": str(args.output_blend.resolve()),
        "output_blend_sha256": sha256_file(args.output_blend),
        "frames_dir": str(args.frames_dir.resolve()),
        "rendered": bool(args.render),
        "fps": args.fps,
        "frame_count": frame_count,
        "resolution": {"width": args.resolution, "height": args.resolution},
        "lead_ms": args.lead_ms,
        "private_source_assets_embedded": False,
        "authoritative_mouth_controls": "categorical_viseme_plus_intensity_and_jaw_open",
        "object_count": len(bpy.data.objects),
    }
    args.manifest.parent.mkdir(parents=True, exist_ok=True)
    args.manifest.write_text(json.dumps(manifest, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    print(json.dumps(manifest, indent=2, sort_keys=True))
    return 0


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except SystemExit:
        raise
    except BaseException:
        traceback.print_exc()
        # Blender's script runner can otherwise report process status 0 after
        # an uncaught Python exception, which is unsafe for CI/render workers.
        os._exit(1)
