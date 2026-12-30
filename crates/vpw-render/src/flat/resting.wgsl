// The picture of a piece that keeps still, put back where it was taken with
// the depth it had.

@group(0) @binding(0) var color : texture_2d<f32>;
@group(0) @binding(1) var depth : texture_depth_2d;

struct RestingIn {
    @builtin(vertex_index) corner : u32,
    // Left, top, right and bottom in clip space.
    @location(0) rect   : vec4<f32>,
    @location(1) offset : vec2<i32>,
};

struct RestingOut {
    @builtin(position) clip : vec4<f32>,
    @location(0) @interpolate(flat) offset : vec2<i32>,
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
