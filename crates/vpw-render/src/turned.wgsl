// Copies the finished picture to a screen that stands on its side.

struct Turn {
    // Clockwise quarter turns.
    quarters : u32,
    pad0 : u32,
    pad1 : u32,
    pad2 : u32,
};

@group(0) @binding(0) var picture : texture_2d<f32>;
@group(0) @binding(1) var<uniform> turn : Turn;

@vertex
fn vs_main(@builtin(vertex_index) i : u32) -> @builtin(position) vec4<f32> {
    // One triangle that covers the screen.
    return vec4<f32>(f32(i & 1u) * 4.0 - 1.0, f32(i >> 1u) * 4.0 - 1.0, 0.0, 1.0);
}

@fragment
fn fs_main(@builtin(position) position : vec4<f32>) -> @location(0) vec4<f32> {
    let at = vec2<i32>(position.xy);
    let last = vec2<i32>(textureDimensions(picture)) - vec2<i32>(1, 1);
    var source = at;
    if (turn.quarters == 1u) {
        source = vec2<i32>(at.y, last.y - at.x);
    } else if (turn.quarters == 2u) {
        source = last - at;
    } else if (turn.quarters == 3u) {
        source = vec2<i32>(last.x - at.y, at.x);
    }
    return textureLoad(picture, source, 0);
}
