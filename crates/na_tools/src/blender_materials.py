"""NieR:Automata materials for Blender, from a `na model-export` / `na area-export`.

The glTF files carry each material's game shader, textures and numbers
(`extras`, which Blender keeps as custom properties). This script rebuilds
every such material's nodes the way the game's shader shades it:

- layered ground (PBS10/PBS11): up to three textures, layer 1 over the first
  UV set, layers 2 and 3 over the second at their own repeat, blended by the
  vertex colour (`_COLOR`: red for layer 2, green for layer 3) against each
  layer's height in its colour map's alpha;
- gloss and metal from the mask, or the material's own numbers where the
  game overrides the mask (`g_bGlossinessOverWrite`, `g_bMetalicOverWrite`);
- the colour tinted or replaced by `g_AlbedoColor` (`g_bAlbedoOverWrite`);
- cut-outs cut at alpha 0.8, decals blended by their alpha, multiply decals
  multiplying what is behind them, constant (unlit) materials unlit.

Use:
  In Blender: import the .gltf (File > Import > glTF 2.0), then open this file
  in the Scripting tab and press Run Script. It fixes every material in the
  scene that came from the export; running it again does no harm.
  From a command line, to import and fix in one go:
    blender --python na_materials.py -- tiles/g11219.gltf props/bg2000/bg2000_lod0.gltf
"""

import os
import sys

import bpy

# The export's folder (written by the exporter); textures are looked up here,
# then next to this script, then next to the .blend.
ROOT = r"@ROOT@"
HERE = os.path.dirname(os.path.abspath(__file__)) if "__file__" in globals() else ""
# Where the game's shaders cut a cut-out.
ALPHA_CUT = 0.8


def find(path):
    rel = path.replace("\\", "/")
    while rel.startswith("../"):
        rel = rel[3:]
    for base in (ROOT, HERE, bpy.path.abspath("//")):
        if base and not base.startswith("@"):
            full = os.path.normpath(os.path.join(base, rel))
            if os.path.exists(full):
                return full
    return None


def load_image(path, data):
    full = find(path)
    if full is None:
        print(f"na_materials: {path} not found (set ROOT at the top of this script)")
        return None
    image = bpy.data.images.load(full, check_existing=True)
    # Alpha is a layer's height or a cut-out, never to be multiplied in.
    image.alpha_mode = "CHANNEL_PACKED"
    if data:
        image.colorspace_settings.name = "Non-Color"
    return image


class Graph:
    """A material's node tree being built, laid out in columns."""

    def __init__(self, material):
        material.use_nodes = True
        self.tree = material.node_tree
        self.tree.nodes.clear()
        self.rows = {}

    def node(self, kind, column, **settings):
        node = self.tree.nodes.new(kind)
        row = self.rows.get(column, 0)
        self.rows[column] = row + 1
        node.location = (column * 260 - 1600, 400 - row * 220)
        for name, value in settings.items():
            setattr(node, name, value)
        return node

    def link(self, output, socket):
        self.tree.links.new(output, socket)

    def feed(self, x, socket):
        """Links an output to `socket`, or sets it to a colour tuple."""
        if isinstance(x, tuple):
            socket.default_value = (*x, 1.0)
        else:
            self.link(x, socket)

    def value(self, x, column):
        """A socket output for `x`: a number becomes a Value node."""
        if isinstance(x, (int, float)):
            node = self.node("ShaderNodeValue", column)
            node.outputs[0].default_value = float(x)
            return node.outputs[0]
        return x

    def math(self, operation, a, b=None, clamp=False, column=5):
        node = self.node("ShaderNodeMath", column, operation=operation, use_clamp=clamp)
        for i, x in enumerate((a, b)):
            if x is None:
                continue
            if isinstance(x, (int, float)):
                node.inputs[i].default_value = float(x)
            else:
                self.link(x, node.inputs[i])
        return node.outputs[0]

    def mix(self, a, b, factor, column=6):
        """Mixes colours (or vectors carried as colours) by `factor`."""
        node = self.node("ShaderNodeMix", column, data_type="RGBA", blend_type="MIX")
        inputs = [s for s in node.inputs if s.type == "RGBA"]
        self.link(self.value(factor, column), node.inputs[0])
        for socket, x in zip(inputs, (a, b)):
            self.feed(x, socket)
        return [s for s in node.outputs if s.type == "RGBA"][0]

    def mix_value(self, a, b, factor, column=6):
        return self.math("ADD", self.math("MULTIPLY", self.math("SUBTRACT", 1.0, factor, column=column), a, column=column),
                         self.math("MULTIPLY", factor, b, column=column), column=column)


def build(material):
    shader = str(material["na_shader"]).upper()
    textures = material["na_textures"].to_dict() if "na_textures" in material else {}
    normals = material["na_normal_gl"].to_dict() if "na_normal_gl" in material else {}
    values = material["na_values"].to_dict() if "na_values" in material else {}

    def val(name, default=0.0):
        return float(values.get(name, default))

    def on(name):
        return val(name) != 0.0

    g = Graph(material)
    uv_sets = {}

    def uv(name, scale):
        key = (name, scale)
        if key not in uv_sets:
            node = g.node("ShaderNodeUVMap", 0, uv_map=name)
            out = node.outputs[0]
            if scale != (1.0, 1.0):
                times = g.node("ShaderNodeVectorMath", 1, operation="MULTIPLY")
                g.link(out, times.inputs[0])
                times.inputs[1].default_value = (scale[0], scale[1], 1.0)
                out = times.outputs[0]
            uv_sets[key] = out
        return uv_sets[key]

    def texture(path, coords, data):
        image = load_image(path, data) if path else None
        if image is None:
            return None
        node = g.node("ShaderNodeTexImage", 2, image=image)
        g.link(coords, node.inputs["Vector"])
        return node

    def slot(*names):
        return next((textures[n] for n in names if n in textures), None)

    def normal_slot(*names):
        return next((normals[n] for n in names if n in normals), None)

    pbs = shader.startswith("PBS")
    layers = 3 if pbs and "g_AlbedoMap3" in textures else 2 if pbs and "g_AlbedoMap2" in textures else 1
    constant = shader.startswith("CNS")
    # Layer 1 and anything else: the first UV set, its repeat already baked in.
    first = uv("UVMap", (1.0, 1.0))
    albedo = texture(slot("g_AlbedoMap", "g_AlbedoMap1"), first, False)
    use_normals = values.get("g_UseNormalMap", 1.0) != 0.0
    normal = texture(normal_slot("g_NormalMap", "g_NormalMap1"), first, True) if use_normals else None
    mask = texture(slot("g_MaskMap"), first, True)

    base = albedo.outputs["Color"] if albedo else (1.0, 1.0, 1.0)
    normal_colour = normal.outputs["Color"] if normal else None
    gloss = val("g_Glossiness", val("g_Glossiness1", 0.3))
    metal = val("g_Metallic", val("g_Metallic1", 0.0))
    if mask is not None:
        split = g.node("ShaderNodeSeparateColor", 3)
        g.link(mask.outputs["Color"], split.inputs[0])
        if not on("g_bMetalicOverWrite"):
            metal = split.outputs[0]
        if not on("g_bGlossinessOverWrite"):
            gloss = split.outputs[1]

    if layers > 1:
        colour = g.node("ShaderNodeAttribute", 3, attribute_name="_COLOR", attribute_type="GEOMETRY")
        rgb = g.node("ShaderNodeSeparateColor", 4)
        g.link(colour.outputs["Color"], rgb.inputs[0])
        soft = max(val("g_InterpolationRate", 0.1), 1e-3)
        second = uv("UVMap.001", (val("g_MaterialTile2_X", 1.0), val("g_MaterialTile2_Y", 1.0)))
        a2 = texture(slot("g_AlbedoMap2"), second, False)
        n2 = texture(normal_slot("g_NormalMap2"), second, True) if use_normals else None
        h1 = albedo.outputs["Alpha"] if albedo else 0.0
        if shader.startswith("PBS11") and on("g_DisableBlendAlpha"):
            h1 = 0.0
        # How much of layer 2: the colour's red over layer 1's height.
        w2 = g.math("DIVIDE", g.math("SUBTRACT", rgb.outputs[0], h1), soft, clamp=True)
        if shader.startswith("PBS11") and a2:
            w2 = g.math("MULTIPLY", w2, a2.outputs["Alpha"])
        if a2:
            base = g.mix(base, a2.outputs["Color"], w2)
        if n2 and normal_colour:
            normal_colour = g.mix(normal_colour, n2.outputs["Color"], w2)
        gloss = g.mix_value(g.value(gloss, 5), val("g_Glossiness2", 0.3), w2)
        metal = g.mix_value(g.value(metal, 5), val("g_Metallic2", 0.0), w2)
        if layers > 2:
            third = uv("UVMap.001", (val("g_MaterialTile3_X", 1.0), val("g_MaterialTile3_Y", 1.0)))
            a3 = texture(slot("g_AlbedoMap3"), third, False)
            n3 = texture(normal_slot("g_NormalMap3"), third, True) if use_normals else None
            h2 = a2.outputs["Alpha"] if a2 else 0.0
            # Layer 3: the colour's green over layer 2's height.
            w3 = g.math("DIVIDE", g.math("SUBTRACT", rgb.outputs[1], h2), soft, clamp=True)
            if a3:
                base = g.mix(base, a3.outputs["Color"], w3, column=7)
            if n3 and normal_colour:
                normal_colour = g.mix(normal_colour, n3.outputs["Color"], w3, column=7)
            gloss = g.mix_value(gloss, val("g_Glossiness3", 0.3), w3, column=7)
            metal = g.mix_value(metal, val("g_Metallic3", 0.0), w3, column=7)

    # The colour: tinted (2) or replaced (1, or no colour map) by g_AlbedoColor.
    tint = (val("g_AlbedoColor_X", 1.0), val("g_AlbedoColor_Y", 1.0), val("g_AlbedoColor_Z", 1.0))
    overwrite = val("g_bAlbedoOverWrite")
    if albedo is None or (0.5 < overwrite <= 1.5):
        base = tint
    elif overwrite > 1.5:
        multiply = g.node("ShaderNodeMix", 8, data_type="RGBA", blend_type="MULTIPLY")
        multiply.inputs[0].default_value = 1.0
        colour_inputs = [s for s in multiply.inputs if s.type == "RGBA"]
        g.link(base, colour_inputs[0])
        colour_inputs[1].default_value = (*tint, 1.0)
        base = [s for s in multiply.outputs if s.type == "RGBA"][0]

    multiply_decal = constant and on("g_UseMultiplicationBlend")
    decal = on("g_Decal") or multiply_decal
    cut = on("g_1BitMask") and not decal
    alpha = albedo.outputs["Alpha"] if albedo else None

    out = g.node("ShaderNodeOutputMaterial", 11)
    if multiply_decal:
        # What is behind it, multiplied by the colour, as much as its alpha says.
        clear = g.node("ShaderNodeBsdfTransparent", 9)
        tinted = g.node("ShaderNodeBsdfTransparent", 9)
        g.feed(base, tinted.inputs["Color"])
        shader_out = g.node("ShaderNodeMixShader", 10)
        g.link(g.value(alpha if alpha else 1.0, 9), shader_out.inputs[0])
        g.link(clear.outputs[0], shader_out.inputs[1])
        g.link(tinted.outputs[0], shader_out.inputs[2])
        g.link(shader_out.outputs[0], out.inputs["Surface"])
        material.surface_render_method = "BLENDED"
        return

    if constant:
        # Unlit: the colour as it is.
        surface = g.node("ShaderNodeEmission", 9)
        g.feed(base, surface.inputs["Color"])
        surface_out = surface.outputs[0]
        if (cut or decal) and alpha:
            clear = g.node("ShaderNodeBsdfTransparent", 9)
            mixed = g.node("ShaderNodeMixShader", 10)
            g.link(g.math("GREATER_THAN", alpha, ALPHA_CUT, column=8) if cut else alpha, mixed.inputs[0])
            g.link(clear.outputs[0], mixed.inputs[1])
            g.link(surface_out, mixed.inputs[2])
            surface_out = mixed.outputs[0]
        g.link(surface_out, out.inputs["Surface"])
    else:
        bsdf = g.node("ShaderNodeBsdfPrincipled", 10)
        g.feed(base, bsdf.inputs["Base Color"])
        g.link(g.value(metal, 8), bsdf.inputs["Metallic"])
        roughness = g.math("MAXIMUM", g.math("SUBTRACT", 1.0, g.value(gloss, 8), column=8), 0.045, column=8)
        g.link(roughness, bsdf.inputs["Roughness"])
        if normal_colour is not None:
            normal_map = g.node("ShaderNodeNormalMap", 9, uv_map="UVMap")
            g.link(normal_colour, normal_map.inputs["Color"])
            g.link(normal_map.outputs[0], bsdf.inputs["Normal"])
        if alpha and cut:
            g.link(g.math("GREATER_THAN", alpha, ALPHA_CUT, column=8), bsdf.inputs["Alpha"])
        elif alpha and decal:
            g.link(alpha, bsdf.inputs["Alpha"])
        g.link(bsdf.outputs[0], out.inputs["Surface"])
    material.surface_render_method = "BLENDED" if decal else "DITHERED"
    if cut or decal:
        material.use_backface_culling = False


def fix_all():
    built = 0
    for material in bpy.data.materials:
        if "na_shader" in material:
            build(material)
            built += 1
    print(f"na_materials: rebuilt {built} materials")


def main():
    argv = sys.argv[sys.argv.index("--") + 1:] if "--" in sys.argv else []
    for path in argv:
        bpy.ops.import_scene.gltf(filepath=os.path.abspath(path))
    fix_all()


main()
