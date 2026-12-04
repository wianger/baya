// Quads of a terminal screen: solid rectangles, coverage glyphs tinted
// with their cell's colour, colour glyphs as they are. Output is
// premultiplied, blended One / OneMinusSrcAlpha, the same sums the CPU
// picture does.

struct Uniforms {
    viewport: vec2<f32>,
    offset: vec2<f32>,
    scale: f32,
    side: f32,
    srgb: u32,
    pad: u32,
}

@group(0) @binding(0) var<uniform> u: Uniforms;
@group(0) @binding(1) var masks: texture_2d_array<f32>;
@group(0) @binding(2) var colors: texture_2d_array<f32>;
@group(0) @binding(3) var pages: sampler;

struct Quad {
    @builtin(vertex_index) corner: u32,
    @location(0) rect: vec4<f32>,
    @location(1) uv: vec4<f32>,
    @location(2) color: vec4<f32>,
    @location(3) what: u32,
}

struct Fragment {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) color: vec4<f32>,
    @location(2) @interpolate(flat) what: u32,
}

@vertex
fn vs(q: Quad) -> Fragment {
    let corner = vec2<f32>(f32(q.corner & 1u), f32(q.corner >> 1u));
    let at = (q.rect.xy + corner * q.rect.zw) * u.scale + u.offset;
    var f: Fragment;
    f.position = vec4<f32>(at.x / u.viewport.x * 2.0 - 1.0, 1.0 - at.y / u.viewport.y * 2.0, 0.0, 1.0);
    f.uv = (q.uv.xy + corner * q.uv.zw) / u.side;
    f.color = q.color;
    f.what = q.what;
    return f;
}

fn linear(c: vec3<f32>) -> vec3<f32> {
    let low = c / 12.92;
    let high = pow((c + 0.055) / 1.055, vec3<f32>(2.4));
    return select(high, low, c <= vec3<f32>(0.04045));
}

@fragment
fn fs(f: Fragment) -> @location(0) vec4<f32> {
    let kind = f.what & 0xffu;
    let page = i32(f.what >> 8u);
    var out: vec4<f32>;
    if kind == 0u {
        out = vec4<f32>(f.color.rgb * f.color.a, f.color.a);
    } else if kind == 1u {
        let a = textureSampleLevel(masks, pages, f.uv, page, 0.0).r * f.color.a;
        out = vec4<f32>(f.color.rgb * a, a);
    } else {
        out = textureSampleLevel(colors, pages, f.uv, page, 0.0) * f.color.a;
    }
    if u.srgb != 0u && out.a > 0.0 {
        out = vec4<f32>(linear(out.rgb / out.a) * out.a, out.a);
    }
    return out;
}
