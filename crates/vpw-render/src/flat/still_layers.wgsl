// The still layers over the table, all in one. See `still_layers.rs`.

// ---- Merging ----

// The photograph's depth, from the layout of `flat.wgsl`.
@group(0) @binding(2) var base_depth : texture_2d<f32>;

struct Blank {
    @location(0)         color   : vec4<f32>,
    @location(1)         through : vec4<f32>,
    @location(2)         kept    : vec4<f32>,
    @builtin(frag_depth) depth   : f32,
};

@vertex
fn vs_full(@builtin(vertex_index) corner : u32) -> @builtin(position) vec4<f32> {
    let at = vec2<f32>(f32((corner << 1u) & 2u), f32(corner & 2u));
    return vec4<f32>(at * 2.0 - 1.0, 0.0, 1.0);
}

// Nothing over the photograph yet: it is kept whole.
@fragment
fn fs_blank(@builtin(position) at : vec4<f32>) -> Blank {
    var out : Blank;
    out.kept = vec4<f32>(1.0);
    out.depth = textureLoad(base_depth, vec2<i32>(at.xy), 0).r;
    return out;
}

// ---- Showing ----

@group(0) @binding(0) var color       : texture_2d<f32>;
@group(0) @binding(1) var through     : texture_2d<f32>;
@group(0) @binding(3) var kept        : texture_2d<f32>;
@group(0) @binding(4) var depth       : texture_depth_2d;
@group(0) @binding(5) var transmitted : texture_2d<f32>;
@group(0) @binding(6) var samp        : sampler;

struct AreaOut {
    @builtin(position) clip : vec4<f32>,
    @location(0)       uv   : vec2<f32>,
};

struct Pixel {
    @location(0)         color : vec4<f32>,
    @builtin(frag_depth) depth : f32,
};

@vertex
fn vs_area(@builtin(vertex_index) corner : u32,
           // Left, top, right and bottom in clip space.
           @location(0) rect : vec4<f32>) -> AreaOut {
    let right = corner == 1u || corner == 2u || corner == 4u;
    let low = corner == 2u || corner == 4u || corner == 5u;
    var out : AreaOut;
    out.clip = vec4<f32>(select(rect.x, rect.z, right), select(rect.y, rect.w, low), 0.0, 1.0);
    out.uv = out.clip.xy * vec2<f32>(0.5, -0.5) + 0.5;
    return out;
}

// What the layers add, the live light from behind included.
fn added(at : vec2<i32>, uv : vec2<f32>) -> vec3<f32> {
    let light = textureSampleLevel(transmitted, samp, uv, 0.0).rgb;
    return textureLoad(color, at, 0).rgb + textureLoad(through, at, 0).rgb * light;
}

// Where every layer covers all three channels alike, one blend does both.
@fragment
fn fs_even(in : AreaOut) -> Pixel {
    let at = vec2<i32>(in.clip.xy);
    var out : Pixel;
    out.color = vec4<f32>(added(at, in.uv), 1.0 - textureLoad(kept, at, 0).r);
    out.depth = textureLoad(depth, at, 0);
    return out;
}

@fragment
fn fs_kept(in : AreaOut) -> @location(0) vec4<f32> {
    return textureLoad(kept, vec2<i32>(in.clip.xy), 0);
}

@fragment
fn fs_added(in : AreaOut) -> Pixel {
    let at = vec2<i32>(in.clip.xy);
    var out : Pixel;
    out.color = vec4<f32>(added(at, in.uv), 0.0);
    out.depth = textureLoad(depth, at, 0);
    return out;
}
