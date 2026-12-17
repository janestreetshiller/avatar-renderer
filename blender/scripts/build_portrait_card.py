#!/usr/bin/env python3
"""Build an isolated 2.5D Avatar portrait card from an RGBA PNG sequence.

Run this script through Blender rather than the system Python::

    blender --background --factory-startup \
      --python blender/scripts/build_portrait_card.py -- \
      --style papier_mache \
      --sequence-first /absolute/path/portrait_000001.png \
      --frame-count 341 --fps 30 --resolution 720 \
      --output-blend /absolute/path/papier_mache.blend \
      --frames-dir /absolute/path/frames \
      --manifest /absolute/path/papier_mache.json --render

The PNGs stay external to the .blend.  The scene contains only card geometry,
procedural material nodes, a fixed studio, and an image-sequence reference.
No source image is packed or copied by this builder.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import math
import os
import re
import sys
import traceback
from pathlib import Path
from typing import Any, Iterable

import bpy
from mathutils import Vector


STYLE_NAMES = ("papier_mache", "smooth")
BUILDER_VERSION = "0.1.0"
SEQUENCE_RE = re.compile(r"^(?P<prefix>.*?)(?P<number>\d{6})(?P<suffix>\.png)$", re.IGNORECASE)

# This setup is deliberately style-independent.  A hash of it is written to
# every manifest so the two style renders can prove camera/background parity.
STUDIO_SPEC: dict[str, Any] = {
    "camera": {
        "location": [0.0, -14.0, 4.0],
        "target": [0.0, 0.0, 2.15],
        "type": "ORTHO",
        "ortho_scale": 9.35,
        "lens_mm": 52.0,
    },
    "background": {
        "location": [0.0, 3.15, 3.0],
        "dimensions": [17.0, 0.16, 12.0],
        "color": "#BFAE9B",
    },
    "floor": {
        "location": [0.0, 0.4, -1.80],
        "dimensions": [17.0, 12.0, 0.16],
        "color": "#AD9985",
    },
    "lights": [
        {
            "name": "KeyLight",
            "type": "AREA",
            "location": [-4.6, -5.0, 8.6],
            "energy": 760.0,
            "size": 4.4,
        },
        {
            "name": "FillLight",
            "type": "AREA",
            "location": [4.8, -2.0, 5.5],
            "energy": 360.0,
            "size": 5.2,
        },
        {
            "name": "RimLight",
            "type": "AREA",
            "location": [0.5, 2.35, 8.2],
            "energy": 620.0,
            "size": 3.0,
        },
    ],
    "world": {"color": "#81766B", "strength": 0.32},
    "card": {
        "center_z": 2.10,
        "shell_dimensions": [6.30, 0.38, 7.48],
        "mat_dimensions": [5.76, 0.18, 6.88],
        "portrait_fit": [5.34, 6.44],
    },
}


def parse_args() -> argparse.Namespace:
    argv = sys.argv[sys.argv.index("--") + 1 :] if "--" in sys.argv else []
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--style", choices=STYLE_NAMES, required=True)
    parser.add_argument("--sequence-first", type=Path, required=True)
    parser.add_argument("--frame-count", type=int, required=True)
    parser.add_argument("--fps", type=int, required=True)
    parser.add_argument("--output-blend", type=Path, required=True)
    parser.add_argument("--frames-dir", type=Path, required=True)
    parser.add_argument("--manifest", type=Path, required=True)
    parser.add_argument("--resolution", type=int, default=720)
    parser.add_argument("--samples", type=int, default=64)
    parser.add_argument("--render", action="store_true")
    args = parser.parse_args(argv)

    if not args.sequence_first.is_file():
        parser.error(f"Sequence first frame does not exist: {args.sequence_first}")
    match = SEQUENCE_RE.match(args.sequence_first.name)
    if match is None or int(match.group("number")) != 1:
        parser.error("--sequence-first must end in 000001.png")
    if args.frame_count <= 0:
        parser.error("--frame-count must be positive")
    if args.fps <= 0:
        parser.error("--fps must be positive")
    if args.resolution < 256 or args.resolution % 2:
        parser.error("--resolution must be an even integer >= 256")
    if not 1 <= args.samples <= 8192:
        parser.error("--samples must be between 1 and 8192")
    return args


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as source:
        for chunk in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def json_sha256(value: Any) -> str:
    encoded = json.dumps(value, sort_keys=True, separators=(",", ":")).encode("utf-8")
    return hashlib.sha256(encoded).hexdigest()


def resolve_sequence(first: Path, frame_count: int) -> tuple[list[Path], str]:
    first = first.resolve()
    match = SEQUENCE_RE.match(first.name)
    if match is None:
        raise ValueError(f"Not a six-digit PNG sequence name: {first.name}")
    prefix = match.group("prefix")
    suffix = match.group("suffix")
    paths = [first.with_name(f"{prefix}{frame:06d}{suffix}") for frame in range(1, frame_count + 1)]
    missing = [str(path) for path in paths if not path.is_file()]
    if missing:
        preview = ", ".join(missing[:5])
        remainder = len(missing) - min(5, len(missing))
        if remainder:
            preview += f" (and {remainder} more)"
        raise FileNotFoundError(f"PNG sequence is not contiguous: {preview}")
    return paths, f"{prefix}%06d{suffix}"


def sequence_digest(paths: Iterable[Path]) -> tuple[str, dict[str, str]]:
    digest = hashlib.sha256()
    hashes: dict[str, str] = {}
    for path in paths:
        file_hash = sha256_file(path)
        hashes[path.name] = file_hash
        digest.update(path.name.encode("utf-8"))
        digest.update(b"\0")
        digest.update(file_hash.encode("ascii"))
        digest.update(b"\n")
    return digest.hexdigest(), hashes


def hex_to_linear(hex_color: str) -> tuple[float, float, float, float]:
    value = hex_color.removeprefix("#")
    if len(value) != 6:
        raise ValueError(f"Expected six-digit RGB hex, received {hex_color!r}")

    def linear(index: int) -> float:
        encoded = int(value[index : index + 2], 16) / 255.0
        if encoded <= 0.04045:
            return encoded / 12.92
        return ((encoded + 0.055) / 1.055) ** 2.4

    return linear(0), linear(2), linear(4), 1.0


def reset_scene() -> None:
    bpy.ops.object.select_all(action="SELECT")
    bpy.ops.object.delete(use_global=False)
    for child in list(bpy.context.scene.collection.children):
        bpy.context.scene.collection.children.unlink(child)
    for collection in list(bpy.data.collections):
        if collection.users == 0:
            bpy.data.collections.remove(collection)
    for datablocks in (
        bpy.data.meshes,
        bpy.data.curves,
        bpy.data.materials,
        bpy.data.cameras,
        bpy.data.lights,
        bpy.data.images,
    ):
        for block in list(datablocks):
            if block.users == 0:
                datablocks.remove(block)


def make_collection(name: str, parent: bpy.types.Collection) -> bpy.types.Collection:
    collection = bpy.data.collections.new(name)
    parent.children.link(collection)
    return collection


def move_to_collection(obj: bpy.types.Object, collection: bpy.types.Collection) -> None:
    for current in list(obj.users_collection):
        current.objects.unlink(obj)
    collection.objects.link(obj)


def mark_role(obj: bpy.types.Object, role: str, *, immutable: bool) -> None:
    obj["character_role"] = role
    obj["character_immutable"] = immutable
    if immutable:
        obj.hide_select = True
        obj.lock_location = (True, True, True)
        obj.lock_rotation = (True, True, True)
        obj.lock_scale = (True, True, True)


def set_principled(shader: bpy.types.Node, socket: str, value: Any) -> None:
    target = shader.inputs.get(socket)
    if target is not None:
        target.default_value = value


def make_constant_material(
    name: str,
    color: str,
    *,
    roughness: float,
    metallic: float = 0.0,
    noise_strength: float = 0.0,
) -> bpy.types.Material:
    material = bpy.data.materials.new(name)
    material.use_nodes = True
    nodes = material.node_tree.nodes
    links = material.node_tree.links
    nodes.clear()

    output = nodes.new("ShaderNodeOutputMaterial")
    output.location = (500, 0)
    shader = nodes.new("ShaderNodeBsdfPrincipled")
    shader.location = (170, 0)
    set_principled(shader, "Base Color", hex_to_linear(color))
    set_principled(shader, "Roughness", roughness)
    set_principled(shader, "Metallic", metallic)
    links.new(shader.outputs["BSDF"], output.inputs["Surface"])

    if noise_strength > 0.0:
        coordinates = nodes.new("ShaderNodeTexCoord")
        coordinates.location = (-720, -180)
        noise = nodes.new("ShaderNodeTexNoise")
        noise.location = (-500, -170)
        noise.inputs["Scale"].default_value = 82.0
        noise.inputs["Detail"].default_value = 4.0
        noise.inputs["Roughness"].default_value = 0.82
        bump = nodes.new("ShaderNodeBump")
        bump.location = (-100, -160)
        bump.inputs["Strength"].default_value = noise_strength
        bump.inputs["Distance"].default_value = 0.045
        links.new(coordinates.outputs["Generated"], noise.inputs["Vector"])
        links.new(noise.outputs["Fac"], bump.inputs["Height"])
        normal = shader.inputs.get("Normal")
        if normal is not None:
            links.new(bump.outputs["Normal"], normal)
    return material


def configure_image_user(node: bpy.types.Node, frame_count: int) -> None:
    user = node.image_user
    user.frame_start = 1
    user.frame_offset = 0
    user.frame_duration = frame_count
    user.use_auto_refresh = True
    if hasattr(user, "use_cyclic"):
        user.use_cyclic = False


def set_transparency_mode(material: bpy.types.Material) -> None:
    # Blender 4.2+ uses surface_render_method; older versions used blend_method.
    if hasattr(material, "surface_render_method"):
        try:
            material.surface_render_method = "DITHERED"
        except (TypeError, ValueError):
            pass
    elif hasattr(material, "blend_method"):
        try:
            material.blend_method = "HASHED"
        except (TypeError, ValueError):
            pass
    material.use_transparency_overlap = False if hasattr(material, "use_transparency_overlap") else True


def make_portrait_material(
    style: str,
    image: bpy.types.Image,
    frame_count: int,
) -> tuple[bpy.types.Material, bpy.types.Node]:
    material = bpy.data.materials.new(f"Portrait_{style}")
    material.use_nodes = True
    set_transparency_mode(material)
    nodes = material.node_tree.nodes
    links = material.node_tree.links
    nodes.clear()

    output = nodes.new("ShaderNodeOutputMaterial")
    output.location = (900, 40)
    mix_shader = nodes.new("ShaderNodeMixShader")
    mix_shader.location = (650, 40)
    transparent = nodes.new("ShaderNodeBsdfTransparent")
    transparent.location = (400, 210)
    shader = nodes.new("ShaderNodeBsdfPrincipled")
    shader.location = (360, -80)
    texture = nodes.new("ShaderNodeTexImage")
    texture.name = "PortraitSequenceTexture"
    texture.label = "External RGBA PNG sequence - never packed"
    texture.location = (-820, 120)
    texture.image = image
    texture.extension = "CLIP"
    texture.interpolation = "Linear"
    configure_image_user(texture, frame_count)

    texcoord = nodes.new("ShaderNodeTexCoord")
    texcoord.location = (-1060, 100)
    links.new(texcoord.outputs["UV"], texture.inputs["Vector"])
    links.new(texture.outputs["Alpha"], mix_shader.inputs[0])
    links.new(transparent.outputs["BSDF"], mix_shader.inputs[1])
    links.new(shader.outputs["BSDF"], mix_shader.inputs[2])
    links.new(mix_shader.outputs["Shader"], output.inputs["Surface"])

    if style == "papier_mache":
        # Two-scale noise plus a distorted wave gives visible pulp and short
        # directional fibres without baking any source pixels into the file.
        coarse = nodes.new("ShaderNodeTexNoise")
        coarse.location = (-810, -150)
        coarse.inputs["Scale"].default_value = 24.0
        coarse.inputs["Detail"].default_value = 5.0
        coarse.inputs["Roughness"].default_value = 0.84
        fine = nodes.new("ShaderNodeTexNoise")
        fine.location = (-810, -390)
        fine.inputs["Scale"].default_value = 235.0
        fine.inputs["Detail"].default_value = 2.4
        fine.inputs["Roughness"].default_value = 0.72
        fibres = nodes.new("ShaderNodeTexWave")
        fibres.location = (-580, -515)
        fibres.wave_type = "BANDS"
        fibres.bands_direction = "X"
        fibres.inputs["Scale"].default_value = 115.0
        fibres.inputs["Distortion"].default_value = 7.5
        fibres.inputs["Detail"].default_value = 4.0
        combine_height = nodes.new("ShaderNodeMixRGB")
        combine_height.location = (-330, -370)
        combine_height.blend_type = "MULTIPLY"
        combine_height.inputs[0].default_value = 0.56
        bump = nodes.new("ShaderNodeBump")
        bump.location = (80, -300)
        bump.inputs["Strength"].default_value = 0.24
        bump.inputs["Distance"].default_value = 0.045
        color_ramp = nodes.new("ShaderNodeValToRGB")
        color_ramp.location = (-310, -95)
        color_ramp.color_ramp.elements[0].position = 0.18
        color_ramp.color_ramp.elements[0].color = (0.78, 0.73, 0.67, 1.0)
        color_ramp.color_ramp.elements[1].position = 0.82
        color_ramp.color_ramp.elements[1].color = (1.08, 1.04, 0.96, 1.0)
        color_mix = nodes.new("ShaderNodeMixRGB")
        color_mix.location = (20, 25)
        color_mix.blend_type = "MULTIPLY"
        color_mix.inputs[0].default_value = 0.18

        links.new(texcoord.outputs["UV"], coarse.inputs["Vector"])
        links.new(texcoord.outputs["UV"], fine.inputs["Vector"])
        links.new(texcoord.outputs["UV"], fibres.inputs["Vector"])
        links.new(fine.outputs["Fac"], combine_height.inputs[1])
        links.new(fibres.outputs["Color"], combine_height.inputs[2])
        links.new(combine_height.outputs["Color"], bump.inputs["Height"])
        links.new(bump.outputs["Normal"], shader.inputs["Normal"])
        links.new(coarse.outputs["Fac"], color_ramp.inputs["Fac"])
        links.new(texture.outputs["Color"], color_mix.inputs[1])
        links.new(color_ramp.outputs["Color"], color_mix.inputs[2])
        links.new(color_mix.outputs["Color"], shader.inputs["Base Color"])
        set_principled(shader, "Roughness", 0.91)
        set_principled(shader, "Specular IOR Level", 0.24)
        set_principled(shader, "Coat Weight", 0.0)
    else:
        subtle = nodes.new("ShaderNodeTexNoise")
        subtle.location = (-390, -210)
        subtle.inputs["Scale"].default_value = 145.0
        subtle.inputs["Detail"].default_value = 2.0
        subtle.inputs["Roughness"].default_value = 0.58
        bump = nodes.new("ShaderNodeBump")
        bump.location = (40, -245)
        bump.inputs["Strength"].default_value = 0.022
        bump.inputs["Distance"].default_value = 0.010
        links.new(texcoord.outputs["UV"], subtle.inputs["Vector"])
        links.new(subtle.outputs["Fac"], bump.inputs["Height"])
        links.new(bump.outputs["Normal"], shader.inputs["Normal"])
        links.new(texture.outputs["Color"], shader.inputs["Base Color"])
        set_principled(shader, "Roughness", 0.30)
        set_principled(shader, "Specular IOR Level", 0.46)
        set_principled(shader, "Coat Weight", 0.12)
        set_principled(shader, "Coat Roughness", 0.20)
    return material, texture


def make_shadow_material(image: bpy.types.Image, frame_count: int) -> bpy.types.Material:
    material = bpy.data.materials.new("PortraitCutoutShadow")
    material.use_nodes = True
    set_transparency_mode(material)
    nodes = material.node_tree.nodes
    links = material.node_tree.links
    nodes.clear()

    output = nodes.new("ShaderNodeOutputMaterial")
    mix = nodes.new("ShaderNodeMixShader")
    transparent = nodes.new("ShaderNodeBsdfTransparent")
    shader = nodes.new("ShaderNodeBsdfPrincipled")
    texture = nodes.new("ShaderNodeTexImage")
    texture.name = "PortraitShadowSequenceTexture"
    texture.label = "External sequence alpha only"
    texture.image = image
    texture.extension = "CLIP"
    texture.interpolation = "Linear"
    configure_image_user(texture, frame_count)
    texcoord = nodes.new("ShaderNodeTexCoord")
    multiply = nodes.new("ShaderNodeMath")
    multiply.operation = "MULTIPLY"
    multiply.inputs[1].default_value = 0.28
    set_principled(shader, "Base Color", (0.012, 0.009, 0.007, 1.0))
    set_principled(shader, "Roughness", 1.0)
    links.new(texcoord.outputs["UV"], texture.inputs["Vector"])
    links.new(texture.outputs["Alpha"], multiply.inputs[0])
    links.new(multiply.outputs[0], mix.inputs[0])
    links.new(transparent.outputs["BSDF"], mix.inputs[1])
    links.new(shader.outputs["BSDF"], mix.inputs[2])
    links.new(mix.outputs["Shader"], output.inputs["Surface"])
    return material


def assign_material(obj: bpy.types.Object, material: bpy.types.Material) -> None:
    obj.data.materials.clear()
    obj.data.materials.append(material)


def add_bevelled_box(
    name: str,
    location: tuple[float, float, float],
    dimensions: tuple[float, float, float],
    bevel: float,
    material: bpy.types.Material,
    collection: bpy.types.Collection,
    *,
    role: str,
    immutable: bool,
) -> bpy.types.Object:
    bpy.ops.mesh.primitive_cube_add(location=location)
    obj = bpy.context.object
    obj.name = name
    obj.dimensions = dimensions
    bpy.ops.object.transform_apply(location=False, rotation=False, scale=True)
    move_to_collection(obj, collection)
    assign_material(obj, material)
    modifier = obj.modifiers.new(name="RoundedEdges", type="BEVEL")
    modifier.width = bevel
    modifier.segments = 8
    modifier.limit_method = "ANGLE"
    if hasattr(modifier, "harden_normals"):
        modifier.harden_normals = True
    for polygon in obj.data.polygons:
        polygon.use_smooth = False
    mark_role(obj, role, immutable=immutable)
    return obj


def add_image_plane(
    name: str,
    width: float,
    height: float,
    location: tuple[float, float, float],
    material: bpy.types.Material,
    collection: bpy.types.Collection,
    *,
    role: str,
) -> bpy.types.Object:
    half_w = width / 2.0
    half_h = height / 2.0
    # Winding points the normal toward the camera at negative Y.
    vertices = [
        (-half_w, 0.0, -half_h),
        (half_w, 0.0, -half_h),
        (half_w, 0.0, half_h),
        (-half_w, 0.0, half_h),
    ]
    mesh = bpy.data.meshes.new(f"{name}Mesh")
    mesh.from_pydata(vertices, [], [(0, 1, 2, 3)])
    mesh.update()
    uv_layer = mesh.uv_layers.new(name="UVMap")
    uvs = ((0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0))
    for loop in mesh.loops:
        uv_layer.data[loop.index].uv = uvs[loop.vertex_index]
    obj = bpy.data.objects.new(name, mesh)
    collection.objects.link(obj)
    obj.location = location
    assign_material(obj, material)
    mark_role(obj, role, immutable=False)
    obj.lock_location = (True, True, True)
    obj.lock_rotation = (True, True, True)
    obj.lock_scale = (True, True, True)
    return obj


def add_area_light(
    spec: dict[str, Any],
    target: Vector,
    collection: bpy.types.Collection,
) -> bpy.types.Object:
    data = bpy.data.lights.new(spec["name"], type=spec["type"])
    data.energy = float(spec["energy"])
    data.shape = "DISK"
    data.size = float(spec["size"])
    obj = bpy.data.objects.new(spec["name"], data)
    collection.objects.link(obj)
    obj.location = spec["location"]
    obj.rotation_euler = (target - obj.location).to_track_quat("-Z", "Y").to_euler()
    mark_role(obj, "studio_light", immutable=True)
    return obj


def add_camera(collection: bpy.types.Collection) -> bpy.types.Object:
    spec = STUDIO_SPEC["camera"]
    data = bpy.data.cameras.new("PortraitCamera")
    data.type = spec["type"]
    data.ortho_scale = float(spec["ortho_scale"])
    data.lens = float(spec["lens_mm"])
    obj = bpy.data.objects.new("PortraitCamera", data)
    collection.objects.link(obj)
    obj.location = spec["location"]
    target = Vector(spec["target"])
    obj.rotation_euler = (target - obj.location).to_track_quat("-Z", "Y").to_euler()
    bpy.context.scene.camera = obj
    mark_role(obj, "studio_camera", immutable=True)
    return obj


def configure_world() -> None:
    world = bpy.data.worlds.new("AvatarStudioWorld") if bpy.context.scene.world is None else bpy.context.scene.world
    world.use_nodes = True
    nodes = world.node_tree.nodes
    background = nodes.get("Background")
    if background is None:
        background = nodes.new("ShaderNodeBackground")
    background.inputs["Color"].default_value = hex_to_linear(STUDIO_SPEC["world"]["color"])
    background.inputs["Strength"].default_value = STUDIO_SPEC["world"]["strength"]
    bpy.context.scene.world = world


def configure_render(
    scene: bpy.types.Scene,
    style: str,
    frames_dir: Path,
    resolution: int,
    fps: int,
    frame_count: int,
    samples: int,
) -> dict[str, Any]:
    frames_dir.mkdir(parents=True, exist_ok=True)
    scene.render.engine = "BLENDER_EEVEE"
    scene.frame_start = 1
    scene.frame_end = frame_count
    scene.frame_step = 1
    scene.render.fps = fps
    scene.render.fps_base = 1.0
    scene.render.resolution_x = resolution
    scene.render.resolution_y = resolution
    scene.render.resolution_percentage = 100
    scene.render.image_settings.file_format = "PNG"
    scene.render.image_settings.color_mode = "RGB"
    scene.render.image_settings.color_depth = "8"
    scene.render.image_settings.compression = 30
    scene.render.filepath = str(frames_dir.resolve() / "frame_")
    scene.render.use_file_extension = True
    scene.render.film_transparent = False
    scene.render.use_compositing = True
    scene.render.use_sequencer = False
    if hasattr(scene, "eevee") and hasattr(scene.eevee, "taa_render_samples"):
        scene.eevee.taa_render_samples = samples

    motion_blur_supported = hasattr(scene.render, "use_motion_blur")
    motion_blur_enabled = False
    if motion_blur_supported:
        scene.render.use_motion_blur = style == "smooth"
        motion_blur_enabled = bool(scene.render.use_motion_blur)
        if style == "smooth" and hasattr(scene.render, "motion_blur_shutter"):
            scene.render.motion_blur_shutter = 0.16

    # Identical transform/color management across styles is more important
    # than adding style-specific contrast in post.
    scene.view_settings.look = "AgX - Medium High Contrast"
    scene.view_settings.exposure = 0.0
    scene.view_settings.gamma = 1.0
    return {
        "motion_blur_supported": motion_blur_supported,
        "motion_blur_enabled": motion_blur_enabled,
        "samples": samples,
    }


def build_scene(
    style: str,
    sequence_first: Path,
    frame_count: int,
) -> dict[str, Any]:
    reset_scene()
    scene = bpy.context.scene
    scene.name = f"AvatarPortraitCard_{style}"
    scene["builder_version"] = BUILDER_VERSION
    scene["style"] = style
    scene["private_media_packed"] = False
    scene["avatar_studio_signature"] = json_sha256(STUDIO_SPEC)

    master = make_collection("AvatarPortraitCard", scene.collection)
    portrait_collection = make_collection("PortraitCard_Isolated", master)
    background_collection = make_collection("Background_Immutable", master)
    floor_collection = make_collection("Floor_Immutable", master)
    camera_collection = make_collection("Camera_Immutable", master)
    lights_collection = make_collection("Lights_Immutable", master)
    for collection, role, immutable in (
        (portrait_collection, "portrait_card", False),
        (background_collection, "background", True),
        (floor_collection, "floor", True),
        (camera_collection, "camera", True),
        (lights_collection, "lights", True),
    ):
        collection["character_role"] = role
        collection["character_immutable"] = immutable

    image = bpy.data.images.load(str(sequence_first.resolve()), check_existing=False)
    image.name = "PortraitSequence_EXTERNAL"
    # Capture the decoded dimensions before switching the datablock from FILE
    # to SEQUENCE; Blender clears ``Image.size`` until the first sequence frame
    # is evaluated after that source transition.
    width_px, height_px = (int(image.size[0]), int(image.size[1]))
    if width_px <= 0 or height_px <= 0:
        raise ValueError(f"Could not read PNG dimensions from {sequence_first}")
    image.source = "SEQUENCE"
    image.filepath = str(sequence_first.resolve())
    image.filepath_raw = str(sequence_first.resolve())
    image.alpha_mode = "STRAIGHT"
    try:
        image.colorspace_settings.name = "sRGB"
    except TypeError:
        pass
    backdrop_material = make_constant_material(
        "StudioBackdrop_Identical",
        STUDIO_SPEC["background"]["color"],
        roughness=0.86,
        noise_strength=0.035,
    )
    floor_material = make_constant_material(
        "StudioFloor_Identical",
        STUDIO_SPEC["floor"]["color"],
        roughness=0.90,
        noise_strength=0.045,
    )
    add_bevelled_box(
        "BackgroundWall",
        tuple(STUDIO_SPEC["background"]["location"]),
        tuple(STUDIO_SPEC["background"]["dimensions"]),
        0.08,
        backdrop_material,
        background_collection,
        role="studio_background",
        immutable=True,
    )
    add_bevelled_box(
        "StudioFloor",
        tuple(STUDIO_SPEC["floor"]["location"]),
        tuple(STUDIO_SPEC["floor"]["dimensions"]),
        0.08,
        floor_material,
        floor_collection,
        role="studio_floor",
        immutable=True,
    )

    paper = style == "papier_mache"
    shell_material = make_constant_material(
        f"CardShell_{style}",
        "#D8C5AD",
        roughness=0.93 if paper else 0.36,
        noise_strength=0.25 if paper else 0.018,
    )
    mat_material = make_constant_material(
        f"PortraitMat_{style}",
        "#E8D9C5",
        roughness=0.95 if paper else 0.42,
        noise_strength=0.21 if paper else 0.012,
    )
    edge_material = make_constant_material(
        f"CardEdge_{style}",
        "#8A6650" if paper else "#9A725B",
        roughness=0.86 if paper else 0.26,
        metallic=0.0 if paper else 0.05,
        noise_strength=0.19 if paper else 0.008,
    )
    card = STUDIO_SPEC["card"]
    center_z = float(card["center_z"])
    add_bevelled_box(
        "PortraitCardShell",
        (0.0, 0.00, center_z),
        tuple(card["shell_dimensions"]),
        0.28,
        edge_material,
        portrait_collection,
        role="portrait_card_shell",
        immutable=False,
    )
    add_bevelled_box(
        "PortraitCardFace",
        (0.0, -0.215, center_z),
        (6.04, 0.13, 7.20),
        0.24,
        shell_material,
        portrait_collection,
        role="portrait_card_face",
        immutable=False,
    )
    add_bevelled_box(
        "PortraitInsetMat",
        (0.0, -0.305, center_z),
        tuple(card["mat_dimensions"]),
        0.20,
        mat_material,
        portrait_collection,
        role="portrait_inset_mat",
        immutable=False,
    )

    aspect = width_px / height_px
    fit_width, fit_height = (float(value) for value in card["portrait_fit"])
    if fit_width / fit_height > aspect:
        portrait_height = fit_height
        portrait_width = portrait_height * aspect
    else:
        portrait_width = fit_width
        portrait_height = portrait_width / aspect

    portrait_material, texture_node = make_portrait_material(style, image, frame_count)
    shadow_material = make_shadow_material(image, frame_count)
    add_image_plane(
        "PortraitCutoutShadow",
        portrait_width,
        portrait_height,
        (0.09, -0.386, center_z - 0.075),
        shadow_material,
        portrait_collection,
        role="portrait_cutout_shadow",
    )
    portrait = add_image_plane(
        "PortraitSequenceCutout",
        portrait_width,
        portrait_height,
        (0.0, -0.408, center_z),
        portrait_material,
        portrait_collection,
        role="portrait_sequence_cutout",
    )
    portrait["external_sequence_first"] = str(sequence_first.resolve())
    portrait["external_sequence_frame_count"] = frame_count
    portrait["source_dimensions_px"] = [width_px, height_px]

    target = Vector(STUDIO_SPEC["camera"]["target"])
    camera = add_camera(camera_collection)
    lights = [add_area_light(spec, target, lights_collection) for spec in STUDIO_SPEC["lights"]]
    configure_world()
    scene.frame_set(1)
    return {
        "scene": scene,
        "image": image,
        "texture_node": texture_node,
        "portrait": portrait,
        "camera": camera,
        "lights": lights,
        "source_dimensions": [width_px, height_px],
        "portrait_dimensions": [portrait_width, portrait_height],
    }


def packed_image_names() -> list[str]:
    packed: list[str] = []
    for image in bpy.data.images:
        packed_file = getattr(image, "packed_file", None)
        packed_files = getattr(image, "packed_files", ())
        if packed_file is not None or len(packed_files) > 0:
            packed.append(image.name)
    return packed


def main() -> int:
    args = parse_args()
    sequence_paths, sequence_pattern = resolve_sequence(args.sequence_first, args.frame_count)
    sequence_sha256, frame_hashes = sequence_digest(sequence_paths)

    parts = build_scene(args.style, sequence_paths[0], args.frame_count)
    render_features = configure_render(
        parts["scene"],
        args.style,
        args.frames_dir,
        args.resolution,
        args.fps,
        args.frame_count,
        args.samples,
    )

    args.output_blend.parent.mkdir(parents=True, exist_ok=True)
    args.manifest.parent.mkdir(parents=True, exist_ok=True)
    bpy.ops.wm.save_as_mainfile(filepath=str(args.output_blend.resolve()))
    if packed_image_names():
        raise RuntimeError(f"Packed images are forbidden: {packed_image_names()}")
    if args.render:
        bpy.ops.render.render(animation=True)
    bpy.ops.wm.save_as_mainfile(filepath=str(args.output_blend.resolve()))
    if packed_image_names():
        raise RuntimeError(f"Packed images are forbidden: {packed_image_names()}")

    manifest = {
        "schema_version": 1,
        "builder": "build_portrait_card.py",
        "builder_version": BUILDER_VERSION,
        "style": args.style,
        "blender_version": bpy.app.version_string,
        "input_sequence": {
            "first_frame": str(sequence_paths[0]),
            "last_frame": str(sequence_paths[-1]),
            "pattern": sequence_pattern,
            "frame_count": args.frame_count,
            "authoring_fixture_sha256": sequence_sha256,
            "first_frame_sha256": frame_hashes[sequence_paths[0].name],
            "last_frame_sha256": frame_hashes[sequence_paths[-1].name],
            "dimensions_px": parts["source_dimensions"],
            "storage": "external_local_image_sequence",
            "packed": False,
        },
        "portrait_card": {
            "dimensions_scene_units": parts["portrait_dimensions"],
            "material_profile": (
                "rough_fibrous_papier_mache_with_procedural_relief"
                if args.style == "papier_mache"
                else "polished_smooth_with_very_subtle_procedural_relief"
            ),
        },
        "studio": {
            "signature_sha256": json_sha256(STUDIO_SPEC),
            "camera_background_floor_lights_immutable": True,
            "camera_and_environment_identical_across_styles": True,
        },
        "render": {
            "requested": bool(args.render),
            "frames_dir": str(args.frames_dir.resolve()),
            "output_pattern": "frame_####.png",
            "frame_start": 1,
            "frame_end": args.frame_count,
            "frame_count": args.frame_count,
            "fps": args.fps,
            "resolution": {"width": args.resolution, "height": args.resolution},
            **render_features,
        },
        "output_blend": str(args.output_blend.resolve()),
        "output_blend_sha256": sha256_file(args.output_blend),
        "object_count": len(bpy.data.objects),
        "external_image_datablock_count": sum(1 for image in bpy.data.images if image.source == "SEQUENCE"),
        "private_source_assets_embedded": False,
        "packed_image_names": packed_image_names(),
    }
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
        # Blender's Python runner can otherwise exit zero after a traceback.
        os._exit(1)
