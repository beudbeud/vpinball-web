// The table's backdrop straight onto the screen, around a flat table.
//
// Goes after `sprite.wgsl` and `tone_mapping.wgsl`. The picture does not change
// from one frame to the next, so where nothing of the table is drawn it has no
// need to go through the scene first.

struct Post {
    texel  : vec4<f32>,
    // y = exposure, w = the tone mapper. See `post.wgsl`.
    params : vec4<f32>,
    inverse_view_projection : mat4x4<f32>,
};

@group(1) @binding(0) var<uniform> post : Post;

@fragment
fn fs_output(in : Out) -> @location(0) vec4<f32> {
    let color = textureSampleLevel(picture, picture_samp, in.uv, 0.0).rgb;
    return vec4<f32>(map_scene(color * post.params.y, u32(post.params.w)), 1.0);
}
