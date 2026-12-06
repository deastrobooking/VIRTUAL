struct MasterEffectGlobals {
    direction: vec2<f32>,
    texel_size: vec2<f32>,
    radius: f32,
    mix_amount: f32,
    mode: u32,
    feedback: f32,
    time_seconds: f32,
    parameter_count: u32,
    pass_index: u32,
    pass_count: u32,
    parameters: array<vec4<f32>, 8>,
    history_valid: u32,
}

@group(0) @binding(0) var effect_sampler: sampler;
@group(0) @binding(1) var original_texture: texture_2d<f32>;
@group(0) @binding(2) var effect_texture: texture_2d<f32>;
@group(0) @binding(3) var<uniform> globals: MasterEffectGlobals;
@group(0) @binding(4) var history_texture: texture_2d<f32>;
@group(0) @binding(5) var custom_history_texture: texture_2d<f32>;

struct VertexOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> VertexOutput {
    let positions = array(
        vec2(-1.0, -1.0),
        vec2( 3.0, -1.0),
        vec2(-1.0,  3.0),
    );
    let uvs = array(
        vec2(0.0, 1.0),
        vec2(2.0, 1.0),
        vec2(0.0, -1.0),
    );
    var output: VertexOutput;
    output.position = vec4(positions[index], 0.0, 1.0);
    output.uv = uvs[index];
    return output;
}

@fragment
fn fs_main(input: VertexOutput) -> @location(0) vec4<f32> {
    let original = textureSample(original_texture, effect_sampler, input.uv);
    let key = clamp(globals.parameters[0].xyz, vec3(0.0), vec3(1.0));
    let tolerance = globals.parameters[0].w;
    let softness = max(globals.parameters[1].x, 0.0001);
    let spill = globals.parameters[1].y;
    let chroma = vec2(original.b - original.g, original.r - original.g);
    let key_chroma = vec2(key.b - key.g, key.r - key.g);
    let distance = length(chroma - key_chroma) * 0.70710678;
    let matte = smoothstep(tolerance, tolerance + softness, distance);
    var rgb = original.rgb;
    let suppress = spill * (1.0 - matte);
    if key.g >= key.r && key.g >= key.b {
        rgb.g = mix(rgb.g, min(rgb.g, max(rgb.r, rgb.b)), suppress);
    } else if key.b >= key.r {
        rgb.b = mix(rgb.b, min(rgb.b, max(rgb.r, rgb.g)), suppress);
    } else {
        rgb.r = mix(rgb.r, min(rgb.r, max(rgb.g, rgb.b)), suppress);
    }
    let keyed = vec4(rgb, original.a * matte);
    return mix(original, keyed, clamp(globals.mix_amount, 0.0, 1.0));
}
