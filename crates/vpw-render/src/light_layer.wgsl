// The additive layers: copies of the geometry that carry the baked light of
// one lamp. Goes after `dynamic_vs.wgsl`.
//
// A baked table draws hundreds of them over each other, more triangles than
// all the rest of the picture. They have none of the lighting of a surface, so
// they get stages of their own instead of a branch in the big ones, which a
// small GPU pays for even when it is not taken.

struct LayerOut {
    // The same position as the surface underneath, bit for bit: the two are
    // coplanar and the depth test lets equals through.
    @builtin(position) @invariant clip : vec4<f32>,
    @location(0) world : vec3<f32>,
    @location(1) uv    : vec2<f32>,
};

@vertex
fn vs_layer(in : VsIn) -> LayerOut {
    var out : LayerOut;
    let world = piece.model * vec4<f32>(in.pos, 1.0);
    out.clip = frame.view_proj * world;
    out.world = world.xyz;
    out.uv = in.uv;
    return out;
}

@fragment
fn fs_layer(in : LayerOut) -> @location(0) vec4<f32> {
    if (any(frame.clip != vec4<f32>(0.0))) {
        if (dot(in.world, frame.clip.xyz) + frame.clip.w < 0.0) {
            discard;
        }
    }
    // `staticColor_Alpha * tex2D(...)`, componentwise and including the alpha
    // (`BasicShader.hlsl:432`): the texture's own alpha is the layer's
    // coverage. Every layer has a texture, white where the table names none.
    let layer = material.base_color * textureSample(tex, samp, in.uv);
    // Empty texels need neither a ball shadow nor an HDR destination blend.
    if (layer.a == 0.0 || all(layer.rgb == vec3<f32>(0.0))) {
        discard;
    }
    return layer * ball_visibility(material.shadow_light, in.world);
}
