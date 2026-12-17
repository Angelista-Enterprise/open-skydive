---
name: blender
description: Model characters, objects and scenes in Blender with blender_script — one complete Python script that builds the whole model, never shortcuts or clicks. Use for anything the user wants made or changed in Blender.
---

# Blender

## The one rule
Build with `blender_script`: one complete script that makes the whole
model. Don't press Blender shortcuts or click its menus to model; the
viewport can't be driven that way. Each run starts from an empty scene, so
to change the model (bigger head, other colour, add a cape) send the whole
script again with the change. Only after the result is on screen, call
`done`.

## How to make it look good
- Plan the parts first: a character is head, hair, eyes (white + pupil +
  shine), brows, mouth, torso, arms, hands, legs, shoes, and the details
  that make it recognisable (a badge, a watch, a logo stripe, a cape).
  Aim for 15–40 parts; a single sphere is not a character.
- Cartoon proportions: big head (about a third of the height), small body,
  thick limbs, big eyes set low on the face.
- Every part: a name, a material with a clear colour, shaded smooth. Soft
  parts get a Subdivision Surface modifier (levels 1–2).
- Put every part under one Empty (the character) so it moves as one.
- Stand it on the ground: feet at z = 0, facing -Y (toward the default
  front view).
- For a known character (Ben 10, Mario, a Pokémon), build a stylised
  version from its signature shapes and colours: silhouette, colour
  blocks, the one prop everyone knows.
- If the result says there was an error, read the traceback line number,
  fix that line and send the whole script again.

## Allowed
Imports: bpy, bmesh, math, mathutils, random, colorsys. No files, no
`bpy.ops.wm`, no names with double underscores: the app saves and opens the
result itself.

## Example: a cartoon hero (adapt it, don't send it unchanged)
```python
import bpy, math

def mat(name, rgb, rough=0.5):
    m = bpy.data.materials.get(name) or bpy.data.materials.new(name)
    m.diffuse_color = (*rgb, 1)
    if m.node_tree is None:
        m.use_nodes = True
    bsdf = m.node_tree.nodes.get("Principled BSDF")
    if bsdf:
        bsdf.inputs["Base Color"].default_value = (*rgb, 1)
        bsdf.inputs["Roughness"].default_value = rough
    return m

root = bpy.data.objects.new("Hero", None)
bpy.context.scene.collection.objects.link(root)

def part(name, kind, loc, scale=(1, 1, 1), rot=(0, 0, 0), color=None, subdiv=0, **kw):
    add = {
        "sphere": bpy.ops.mesh.primitive_uv_sphere_add,
        "cube": bpy.ops.mesh.primitive_cube_add,
        "cylinder": bpy.ops.mesh.primitive_cylinder_add,
        "cone": bpy.ops.mesh.primitive_cone_add,
        "torus": bpy.ops.mesh.primitive_torus_add,
    }[kind]
    add(location=loc, rotation=rot, **kw)
    o = bpy.context.active_object
    o.name = name
    o.scale = scale
    if color:
        o.data.materials.append(mat(*color))
    if subdiv:
        o.modifiers.new("Smooth", "SUBSURF").levels = subdiv
    for p in o.data.polygons:
        p.use_smooth = True
    o.parent = root
    return o

SKIN = ("Skin", (0.96, 0.76, 0.62))
HAIR = ("Hair", (0.30, 0.18, 0.08))
SHIRT = ("Shirt", (0.10, 0.10, 0.12))
STRIPE = ("Stripe", (0.95, 0.95, 0.95))
PANTS = ("Pants", (0.25, 0.45, 0.25))
SHOE = ("Shoe", (0.15, 0.15, 0.15), 0.3)
WHITE = ("Eye White", (1, 1, 1), 0.2)
PUPIL = ("Pupil", (0.05, 0.25, 0.10), 0.2)
GLOW = ("Gadget Green", (0.20, 0.95, 0.30), 0.2)

# Head and face
part("Head", "sphere", (0, 0, 2.05), (0.62, 0.58, 0.66), color=SKIN, subdiv=1)
for side in (-1, 1):
    part(f"Eye White {side}", "sphere", (0.22 * side, -0.50, 2.12), (0.15, 0.08, 0.19), color=WHITE)
    part(f"Pupil {side}", "sphere", (0.22 * side, -0.57, 2.10), (0.08, 0.04, 0.11), color=PUPIL)
    part(f"Brow {side}", "cube", (0.22 * side, -0.52, 2.36), (0.13, 0.03, 0.03), (0, 0.15 * side, 0), color=HAIR)
    part(f"Ear {side}", "sphere", (0.62 * side, -0.02, 2.05), (0.08, 0.06, 0.13), color=SKIN)
part("Nose", "sphere", (0, -0.60, 1.98), (0.05, 0.05, 0.05), color=SKIN)
part("Mouth", "torus", (0, -0.52, 1.80), (0.12, 0.12, 0.12), (math.radians(80), 0, 0),
     color=("Mouth", (0.5, 0.1, 0.1)), major_radius=1, minor_radius=0.15)
# Spiky hair: a cap plus cones
part("Hair Cap", "sphere", (0, 0.05, 2.30), (0.64, 0.60, 0.45), color=HAIR, subdiv=1)
for i, (x, z, tilt) in enumerate([(-0.35, 2.62, -0.5), (0, 2.72, 0), (0.35, 2.62, 0.5), (-0.15, 2.66, -0.2), (0.18, 2.68, 0.25)]):
    part(f"Hair Spike {i}", "cone", (x, -0.15, z), (0.16, 0.16, 0.30), (-0.6, tilt, 0), color=HAIR, radius1=1, depth=1)

# Body: stretched spheres overlap into one soft shape (smoothed cylinders
# come out ribbed). A stripe is a thin sphere just wider than the torso.
part("Torso", "sphere", (0, 0, 1.15), (0.40, 0.30, 0.44), color=SHIRT, subdiv=1)
part("Shirt Stripe", "sphere", (0, 0, 1.15), (0.08, 0.315, 0.42), color=STRIPE, subdiv=1)
part("Hips", "sphere", (0, 0, 0.76), (0.36, 0.27, 0.20), color=PANTS, subdiv=1)
part("Neck", "sphere", (0, 0, 1.58), (0.13, 0.13, 0.12), color=SKIN)

# Arms hang from the shoulders and overlap the torso so nothing floats.
# Tilt a limb with rotation about Y: -angle * side leans its bottom outward.
for side in (-1, 1):
    part(f"Shoulder {side}", "sphere", (0.40 * side, 0, 1.40), (0.15, 0.15, 0.15), color=SHIRT, subdiv=1)
    part(f"Upper Arm {side}", "sphere", (0.48 * side, 0, 1.17), (0.11, 0.11, 0.24), (0, -0.25 * side, 0), color=SKIN, subdiv=1)
    part(f"Forearm {side}", "sphere", (0.56 * side, 0, 0.84), (0.10, 0.10, 0.20), (0, -0.15 * side, 0), color=SKIN, subdiv=1)
    part(f"Hand {side}", "sphere", (0.60 * side, 0, 0.62), (0.12, 0.10, 0.12), color=SKIN, subdiv=1)
# A watch: a torus lies flat, so it rings a vertical forearm as it is. A face
# turned toward the viewer: rotate 90° about X, then keep the thin scale on Z.
part("Wrist Gadget", "torus", (-0.58, 0, 0.72), color=SHIRT, major_radius=0.10, minor_radius=0.035)
part("Gadget Face", "cylinder", (-0.58, -0.11, 0.72), (0.07, 0.07, 0.02), (math.radians(90), 0, 0), color=GLOW)

# Legs and shoes, feet on the ground
for side in (-1, 1):
    part(f"Leg {side}", "sphere", (0.17 * side, 0, 0.40), (0.13, 0.13, 0.27), color=PANTS, subdiv=1)
    part(f"Shoe {side}", "sphere", (0.17 * side, -0.08, 0.09), (0.16, 0.25, 0.10), color=SHOE, subdiv=1)

# A ground disc so it doesn't float
part("Ground", "cylinder", (0, 0, -0.01), (1.6, 1.6, 0.01), color=("Ground", (0.8, 0.8, 0.85)))
```
