// The picture of a piece that keeps still, put back where it was taken with
// the depth it had.

@group(0) @binding(0) var color : texture_2d<f32>;
@group(0) @binding(1) var depth : texture_depth_2d;
// See-through pieces only: how much of the light behind them comes through, and
// that light.
@group(0) @binding(2) var through : texture_2d<f32>;
@group(0) @binding(3) var transmitted : texture_2d<f32>;
@group(0) @binding(4) var transmitted_samp : sampler;

struct RestingIn {
    @builtin(vertex_index) corner : u32,
    // Left, top, right and bottom in clip space.
    @location(0) rect   : vec4<f32>,
    @location(1) offset : vec2<i32>,
    // How much of a see-through piece or of a light there is.
    @location(2) fade   : vec3<f32>,
};

struct RestingOut {
    @builtin(position) clip : vec4<f32>,
    @location(0) @interpolate(flat) offset : vec2<i32>,
    // Where on the screen.
    @location(1) uv : vec2<f32>,
    @location(2) @interpolate(flat) fade : vec3<f32>,
};

struct Pixel {
    @location(0)         color : vec4<f32>,
    @builtin(frag_depth) depth : f32,
};

@vertex
fn vs_main(in : RestingIn) -> RestingOut {
    let right = in.corner == 1u || in.corner == 2u || in.corner == 4u;
    let low = in.corner == 2u || in.corner == 4u || in.corner == 5u;
    var out : RestingOut;
    out.clip = vec4<f32>(select(in.rect.x, in.rect.z, right),
                         select(in.rect.y, in.rect.w, low), 0.0, 1.0);
    out.offset = in.offset;
    out.fade = in.fade;
    out.uv = out.clip.xy * vec2<f32>(0.5, -0.5) + 0.5;
    return out;
}

@fragment
fn fs_main(in : RestingOut) -> Pixel {
    let at = vec2<i32>(in.clip.xy) + in.offset;
    var out : Pixel;
    out.depth = textureLoad(depth, at, 0);
    if (out.depth >= 1.0) {
        discard;
    }
    out.color = textureLoad(color, at, 0);
    return out;
}

struct Merged {
    @location(0)         color   : vec4<f32>,
    @location(1)         through : vec4<f32>,
    @location(2)         kept    : vec4<f32>,
    @builtin(frag_depth) depth   : f32,
};

// Into the sum of the still layers. See `still_layers.rs`.
@fragment
fn fs_merge(in : RestingOut) -> Merged {
    let at = vec2<i32>(in.clip.xy) + in.offset;
    var out : Merged;
    out.depth = textureLoad(depth, at, 0);
    if (out.depth >= 1.0) {
        discard;
    }
    out.color = textureLoad(color, at, 0) * in.fade.x;
    out.through = vec4<f32>(textureLoad(through, at, 0).rgb * in.fade.x, out.color.a);
    out.kept = vec4<f32>(0.0, 0.0, 0.0, out.color.a);
    return out;
}

// The light behind it is the live one.
@fragment
fn fs_see_through(in : RestingOut) -> Pixel {
    let at = vec2<i32>(in.clip.xy) + in.offset;
    var out : Pixel;
    out.depth = textureLoad(depth, at, 0);
    if (out.depth >= 1.0) {
        discard;
    }
    let light = textureSampleLevel(transmitted, transmitted_samp, in.uv, 0.0).rgb;
    out.color = in.fade.x * (textureLoad(color, at, 0)
        + vec4<f32>(textureLoad(through, at, 0).rgb * light, 0.0));
    return out;
}

// Added to what it lies on.
@fragment
fn fs_light(in : RestingOut) -> Pixel {
    let at = vec2<i32>(in.clip.xy) + in.offset;
    var out : Pixel;
    out.depth = textureLoad(depth, at, 0);
    if (out.depth >= 1.0) {
        discard;
    }
    out.color = vec4<f32>(textureLoad(color, at, 0).rgb * in.fade, 1.0);
    return out;
}

// The same into the sum of the still layers, where it covers nothing.
@fragment
fn fs_merge_light(in : RestingOut) -> Merged {
    let at = vec2<i32>(in.clip.xy) + in.offset;
    var out : Merged;
    out.depth = textureLoad(depth, at, 0);
    if (out.depth >= 1.0) {
        discard;
    }
    out.color = vec4<f32>(textureLoad(color, at, 0).rgb * in.fade, 0.0);
    return out;
}

// ---- which cells of the atlas have anything in them. See `cells.rs`. -------

const CELL : i32 = 16;
// Less than this is not seen, even on black.
const FAINT : f32 = 0.0005;

@vertex
fn vs_whole(@builtin(vertex_index) corner : u32) -> @builtin(position) vec4<f32> {
    return vec4<f32>(f32(corner & 1u) * 4.0 - 1.0, f32(corner >> 1u) * 4.0 - 1.0, 0.0, 1.0);
}

@fragment
fn fs_piece_cell(@builtin(position) at : vec4<f32>) -> @location(0) vec4<f32> {
    let first = vec2<i32>(at.xy) * CELL;
    let end = min(first + CELL, vec2<i32>(textureDimensions(depth)));
    for (var y = first.y; y < end.y; y++) {
        for (var x = first.x; x < end.x; x++) {
            if (textureLoad(depth, vec2<i32>(x, y), 0) < 1.0) {
                return vec4<f32>(1.0);
            }
        }
    }
    return vec4<f32>(0.0);
}

@fragment
fn fs_light_cell(@builtin(position) at : vec4<f32>) -> @location(0) vec4<f32> {
    let first = vec2<i32>(at.xy) * CELL;
    let end = min(first + CELL, vec2<i32>(textureDimensions(color)));
    for (var y = first.y; y < end.y; y++) {
        for (var x = first.x; x < end.x; x++) {
            if (any(textureLoad(color, vec2<i32>(x, y), 0).rgb > vec3<f32>(FAINT))) {
                return vec4<f32>(1.0);
            }
        }
    }
    return vec4<f32>(0.0);
}
