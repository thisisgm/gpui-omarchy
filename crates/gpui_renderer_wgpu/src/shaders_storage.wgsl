// Storage-buffer instance transport. Concatenated after `shaders.wgsl` on backends
// with storage buffer support; `shaders_webgl.wgsl` is the WebGL2 counterpart that
// decodes the same records from a texture instead.
//
// All buffers share `@group(1) @binding(0)` because each pipeline binds only the
// buffer its own entry points read.

@group(1) @binding(0) var<storage, read> b_quads: array<Quad>;
@group(1) @binding(0) var<storage, read> b_shadows: array<Shadow>;
@group(1) @binding(0) var<storage, read> b_underlines: array<Underline>;
@group(1) @binding(0) var<storage, read> b_mono_sprites: array<MonochromeSprite>;
@group(1) @binding(0) var<storage, read> b_poly_sprites: array<PolychromeSprite>;

fn load_quad(instance_id: u32) -> Quad {
    return b_quads[instance_id];
}

fn load_shadow(instance_id: u32) -> Shadow {
    return b_shadows[instance_id];
}

@group(1) @binding(0) var<storage, read> b_path_tiles: array<PathTile>;
@group(1) @binding(1) var<storage, read> b_path_curves: array<PathCurve>;
@group(1) @binding(2) var<storage, read> b_path_paints: array<PathPaint>;

fn load_path_tile(instance_id: u32) -> PathTile {
    return b_path_tiles[instance_id];
}

fn load_path_curve(index: u32) -> PathCurve {
    return b_path_curves[index];
}

fn load_path_paint(index: u32) -> PathPaint {
    return b_path_paints[index];
}

fn load_underline(instance_id: u32) -> Underline {
    return b_underlines[instance_id];
}

fn load_mono_sprite(instance_id: u32) -> MonochromeSprite {
    return b_mono_sprites[instance_id];
}

fn load_poly_sprite(instance_id: u32) -> PolychromeSprite {
    return b_poly_sprites[instance_id];
}

// --- compact monochrome sprites --- //

// A sprite that is drawn untransformed, at a whole number of pixels in size. Each `vec2<u32>` is
// packed into one word, with x in its low half.
struct CompactMonoSprite {
    origin: vec2<f32>,
    size: u32,
    tile_origin: u32,
    tile_size: u32,
    style: u32,
}

// What the sprites of a line of text have in common.
struct SpriteStyle {
    color: Hsla,
    content_mask: Bounds,
}

@group(1) @binding(0) var<storage, read> b_compact_mono_sprites: array<CompactMonoSprite>;
@group(1) @binding(1) var<storage, read> b_sprite_styles: array<SpriteStyle>;

fn unpack_u16x2(packed: u32) -> vec2<u32> {
    return vec2<u32>(packed & 0xffffu, packed >> 16u);
}

@vertex
fn vs_compact_mono_sprite(@builtin(vertex_index) vertex_id: u32, @builtin(instance_index) instance_id: u32) -> MonoSpriteVarying {
    let unit_vertex = vec2<f32>(f32(vertex_id & 1u), 0.5 * f32(vertex_id & 2u));
    let compact_sprite = b_compact_mono_sprites[instance_id];
    let style = b_sprite_styles[compact_sprite.style];

    // Taking the same path as a full sprite keeps the pixels the same.
    var sprite: MonochromeSprite;
    sprite.tile.bounds.origin = vec2<i32>(unpack_u16x2(compact_sprite.tile_origin));
    sprite.tile.bounds.size = vec2<i32>(unpack_u16x2(compact_sprite.tile_size));
    sprite.bounds = Bounds(compact_sprite.origin, vec2<f32>(unpack_u16x2(compact_sprite.size)));
    sprite.content_mask = style.content_mask;
    sprite.color = style.color;
    sprite.transformation.rotation_scale = mat2x2<f32>(1.0, 0.0, 0.0, 1.0);
    return mono_sprite_vertex(unit_vertex, sprite);
}
