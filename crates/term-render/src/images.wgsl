// Terminal images, or the quiet blocks standing in for them: premultiplied
// texels at the level the renderer picked, bilinear or nearest, the same
// sums the CPU picture does.

struct Uniforms {
    viewport: vec2<f32>,
    offset: vec2<f32>,
    scale: f32,
    side: f32,
    srgb: u32,
    pad: u32,
}

@group(0) @binding(0) var<uniform> u: Uniforms;
@group(1) @binding(0) var image: texture_2d<f32>;
@group(1) @binding(1) var filtered: sampler;
@group(1) @binding(2) var nearest: sampler;

struct Instance {
    @builtin(vertex_index) corner: u32,
    @location(0) rect: vec4<f32>,
    @location(1) uv: vec4<f32>,
    @location(2) color: vec4<f32>,
    @location(3) lod: f32,
    @location(4) flags: u32,
}

struct Fragment {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) color: vec4<f32>,
    @location(2) lod: f32,
    @location(3) @interpolate(flat) flags: u32,
}

@vertex
fn vs(i: Instance) -> Fragment {
    let corner = vec2<f32>(f32(i.corner & 1u), f32(i.corner >> 1u));
    let at = (i.rect.xy + corner * i.rect.zw) * u.scale + u.offset;
    var f: Fragment;
    f.position = vec4<f32>(at.x / u.viewport.x * 2.0 - 1.0, 1.0 - at.y / u.viewport.y * 2.0, 0.0, 1.0);
    f.uv = mix(i.uv.xy, i.uv.zw, corner);
    f.color = i.color;
    f.lod = i.lod;
    f.flags = i.flags;
    return f;
}

fn linear(c: vec3<f32>) -> vec3<f32> {
    let low = c / 12.92;
    let high = pow((c + 0.055) / 1.055, vec3<f32>(2.4));
    return select(high, low, c <= vec3<f32>(0.04045));
}

@fragment
fn fs(f: Fragment) -> @location(0) vec4<f32> {
    var out: vec4<f32>;
    if (f.flags & 2u) != 0u {
        out = vec4<f32>(f.color.rgb * f.color.a, f.color.a);
    } else if (f.flags & 1u) != 0u {
        out = textureSampleLevel(image, nearest, f.uv, f.lod);
    } else {
        out = textureSampleLevel(image, filtered, f.uv, f.lod);
    }
    if u.srgb != 0u && out.a > 0.0 {
        out = vec4<f32>(linear(out.rgb / out.a) * out.a, out.a);
    }
    return out;
}
