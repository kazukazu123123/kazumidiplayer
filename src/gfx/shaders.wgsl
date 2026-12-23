// Every pipeline shares one vertex shader and picks a fragment entry point.

struct Fragment {
    @builtin(position) position: vec4f,
    @location(0) uv: vec2f,
    @location(1) color: vec4f,
}

@group(0) @binding(0) var source: texture_2d<f32>;
@group(0) @binding(1) var source_sampler: sampler;

// Group 1 holds either the key colors or the effect parameters.
@group(1) @binding(0) var key_hits: texture_2d<f32>;
@group(1) @binding(0) var<uniform> bend_params: BendParams;
@group(1) @binding(0) var<uniform> blur_params: BlurParams;

@vertex
fn vertex(
    @location(0) position: vec2f,
    @location(1) uv: vec2f,
    @location(2) color: vec4f,
) -> Fragment {
    return Fragment(vec4f(position, 0.0, 1.0), uv, color);
}

@fragment
fn sprite(in: Fragment) -> @location(0) vec4f {
    return textureSample(source, source_sampler, in.uv) * in.color;
}

// Fills a mip level from the one above it.
@vertex
fn mipmap_vertex(@builtin(vertex_index) index: u32) -> Fragment {
    // One triangle that covers the whole target.
    let uv = vec2f(f32((index << 1u) & 2u), f32(index & 2u));
    let position = vec4f(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, 0.0, 1.0);
    return Fragment(position, uv, vec4f(1.0));
}

@fragment
fn mipmap(in: Fragment) -> @location(0) vec4f {
    return textureSampleLevel(source, source_sampler, in.uv, 0.0);
}

// Piano keys. `source` maps out the keys: R is the note number times two, G is
// 1.0 on white and 0.5 on black keys, B runs from 0 to 1 across the key, and A
// is 0 on the gaps between keys.
@fragment
fn keyboard(in: Fragment) -> @location(0) vec4f {
    let key = textureSampleLevel(source, source_sampler, in.uv, 0.0);
    if key.a < 0.5 {
        return vec4f(0.05, 0.05, 0.05, 1.0);
    }

    let note = i32(key.r * 255.0 / 2.0 + 0.5);
    let is_white = key.g > 0.7;
    let across = abs(key.b * 2.0 - 1.0);
    let down = in.uv.y;

    var color: vec3f;
    if is_white {
        let gradient = 1.0 - down * 0.1;
        let curve = 1.0 - pow(across, 4.0) * 0.06;
        color = vec3f(gradient * curve);
    } else {
        let gradient = 0.1 + down * 0.2;
        let highlight = smoothstep(0.0, 0.05, down) * (1.0 - smoothstep(0.05, 0.15, down));
        let side = 1.0 - pow(across, 8.0);
        color = vec3f(gradient + highlight * 0.1) * (0.7 + 0.3 * side);
    }

    let hit = textureLoad(key_hits, vec2i(note, 0), 0);
    if hit.a > 0.1 {
        let glow = exp(-down * 15.0) * 0.8;
        let press = smoothstep(0.1, 1.0, down) * 0.2;
        color = mix(color, hit.rgb, 0.7) + glow * hit.rgb - press;
    }

    // Shadow at the bottom.
    let shadow = smoothstep(0.8, 1.0, down);
    return vec4f(color * (1.0 - shadow * 0.5), 1.0);
}

struct BendParams {
    amount: f32,
    range: f32,
    max_degrees: f32,
    curve_power: f32,
    window_size: vec2f,
    // Rows of `source` holding the window, without its transparent padding.
    window_top: f32,
    window_bottom: f32,
}

// Bends a window along with the pitch wheel. The middle stays in place and the
// left and right edges move the most.
@fragment
fn bend(in: Fragment) -> @location(0) vec4f {
    let p = bend_params;
    let edge = pow(abs(in.uv.x - 0.5) * 2.0, p.curve_power);

    // Displacement scales linearly with the pitch bend range so extreme ranges
    // keep growing instead of wrapping around tan().
    let max_offset = tan(radians(p.max_degrees)) * (p.window_size.x * 0.5) / max(p.window_size.y, 1.0);
    let offset = p.amount * max_offset * (p.range / 12.0) * edge;

    let row = in.uv.y + offset * (p.window_bottom - p.window_top);
    // Anything that maps outside the window is padding.
    if row < p.window_top || row > p.window_bottom {
        return vec4f(0.0);
    }
    return textureSampleLevel(source, source_sampler, vec2f(in.uv.x, row), 0.0) * in.color;
}

struct BlurParams {
    region_min: vec2f,
    region_max: vec2f,
    // One texel along the axis being blurred.
    step: vec2f,
    radius: f32,
}

// One axis of a Gaussian blur, limited to a region.
@fragment
fn blur(in: Fragment) -> @location(0) vec4f {
    let p = blur_params;
    let outside = any(in.uv < p.region_min) || any(in.uv > p.region_max);
    if outside || p.radius <= 0.5 {
        return textureSampleLevel(source, source_sampler, in.uv, 0.0) * in.color;
    }

    let sigma = p.radius / 2.0;
    // Reach out to 3 sigma. Cutting off at 2 sigma ends the tail at 13.5% of the
    // peak, which leaves a visible bloom-like shelf around bright text and thin
    // lines. At 3 sigma it is 1.1% and invisible.
    let taps = i32(ceil(sigma * 3.0));
    var sum = vec4f(0.0);
    var total = 0.0;
    for (var i = -taps; i <= taps; i++) {
        let uv = in.uv + p.step * f32(i);
        // Drop samples outside the region together with their weight, so pixels
        // out there do not bleed in. Clamping to the edge instead would pile half
        // the kernel onto the outermost row and show up as a band.
        if any(uv < p.region_min) || any(uv > p.region_max) {
            continue;
        }
        let distance = f32(i);
        let weight = exp(-(distance * distance) / (2.0 * sigma * sigma));
        sum += textureSampleLevel(source, source_sampler, uv, 0.0) * weight;
        total += weight;
    }
    return sum / total * in.color;
}
