// Dual filter blur for `BackdropBlur`, after "Bandwidth-Efficient Rendering" (Marius Bjorge) with
// the filters of "Next Generation Post Processing in Call of Duty: Advanced Warfare" (Jorge
// Jimenez). This is a module of its own, built when a scene first has a blur, and it needs no
// storage buffers.

struct BlurParams {
    // The left, top, right and bottom edge of what the pass draws, in pixels of its target.
    target_rect: vec4<f32>,
    target_size: vec2<f32>,
    // The size of a source texel, if the whole source is 1 by 1.
    source_texel: vec2<f32>,
    // Where the target is in the source, in source texels: position * scale + offset.
    source_offset: vec2<f32>,
    source_scale: f32,
    // The distance between neighboring taps, in source texels.
    tap_offset: f32,
    // The centers of the first and the last source texel that may be read.
    source_limits: vec4<f32>,
    // The origin and size of the blur and of its mask, in pixels of the frame.
    bounds: vec4<f32>,
    content_mask: vec4<f32>,
    // Top left, top right, bottom right and bottom left.
    corner_radii: vec4<f32>,
    opacity: f32,
    pad_0: f32,
    pad_1: f32,
    pad_2: f32,
}

@group(0) @binding(0) var<uniform> params: BlurParams;
@group(1) @binding(0) var t_source: texture_2d<f32>;
@group(1) @binding(1) var s_source: sampler;

@vertex
fn vs_blur(@builtin(vertex_index) vertex_id: u32) -> @builtin(position) vec4<f32> {
    let unit_vertex = vec2<f32>(f32(vertex_id & 1u), 0.5 * f32(vertex_id & 2u));
    let position = mix(params.target_rect.xy, params.target_rect.zw, unit_vertex);
    let clip = position / params.target_size * vec2<f32>(2.0, -2.0) + vec2<f32>(-1.0, 1.0);
    return vec4<f32>(clip, 0.0, 1.0);
}

fn source_position(position: vec4<f32>) -> vec2<f32> {
    return position.xy * params.source_scale + params.source_offset;
}

// Reads the source at a number of tap offsets from `center`. What is past the limits repeats the
// texels at the edge, so nothing from outside of the blurred region gets in.
fn tap(center: vec2<f32>, x: f32, y: f32) -> vec4<f32> {
    let position = center + vec2<f32>(x, y) * params.tap_offset;
    let inside = clamp(position, params.source_limits.xy, params.source_limits.zw);
    return textureSampleLevel(t_source, s_source, inside * params.source_texel, 0.0);
}

// 13 taps: a square of 4 in the middle, which counts for half, and 4 squares around it that share
// their corners.
@fragment
fn fs_downsample(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let center = source_position(position);
    let middle = tap(center, -1.0, -1.0) + tap(center, 1.0, -1.0)
        + tap(center, -1.0, 1.0) + tap(center, 1.0, 1.0);
    let edges = tap(center, 0.0, -2.0) + tap(center, -2.0, 0.0)
        + tap(center, 2.0, 0.0) + tap(center, 0.0, 2.0);
    let corners = tap(center, -2.0, -2.0) + tap(center, 2.0, -2.0)
        + tap(center, -2.0, 2.0) + tap(center, 2.0, 2.0);
    return (middle + tap(center, 0.0, 0.0)) * 0.125 + edges * 0.0625 + corners * 0.03125;
}

// 9 taps, weighted as a tent.
fn tent(center: vec2<f32>) -> vec4<f32> {
    let edges = tap(center, 0.0, -1.0) + tap(center, -1.0, 0.0)
        + tap(center, 1.0, 0.0) + tap(center, 0.0, 1.0);
    let corners = tap(center, -1.0, -1.0) + tap(center, 1.0, -1.0)
        + tap(center, -1.0, 1.0) + tap(center, 1.0, 1.0);
    return tap(center, 0.0, 0.0) * 0.25 + edges * 0.125 + corners * 0.0625;
}

@fragment
fn fs_upsample(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    return tent(source_position(position));
}

fn pick_corner_radius(center_to_point: vec2<f32>) -> f32 {
    let left = center_to_point.x < 0.0;
    if (center_to_point.y < 0.0) {
        return select(params.corner_radii.y, params.corner_radii.x, left);
    }
    return select(params.corner_radii.z, params.corner_radii.w, left);
}

// How much of a pixel shows the blur. The edge is the one that `fs_quad` draws for a quad with the
// same bounds and corners.
fn coverage(position: vec2<f32>) -> f32 {
    let from_mask = position - params.content_mask.xy;
    if (any(from_mask < vec2<f32>(0.0)) || any(from_mask > params.content_mask.zw)) {
        return 0.0;
    }
    let half_size = params.bounds.zw * 0.5;
    let center_to_point = position - params.bounds.xy - half_size;
    let radius = pick_corner_radius(center_to_point);
    let to_corner_center = abs(center_to_point) - half_size + radius;
    let distance = length(max(vec2<f32>(0.0), to_corner_center))
        + min(0.0, max(to_corner_center.x, to_corner_center.y)) - radius;
    return clamp(0.5 - distance, 0.0, 1.0) * params.opacity;
}

// Makes room for the blur in the frame, which is multiplied by one minus this alpha.
@fragment
fn fs_erase(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    return vec4<f32>(0.0, 0.0, 0.0, coverage(position.xy));
}

// Adds the blur to the room that `fs_erase` made. Together they mix premultiplied colors and their
// alpha, which a single pass of alpha blending can't do for a frame that isn't opaque.
@fragment
fn fs_composite(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    return tent(source_position(position)) * coverage(position.xy);
}

@fragment
fn fs_copy(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    return textureLoad(t_source, vec2<i32>(position.xy), 0);
}
