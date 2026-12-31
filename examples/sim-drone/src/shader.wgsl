// Copyright 2026 Anton Gravestam
// SPDX-License-Identifier: Apache-2.0
// One light, one shadow map, a sea that only exists here, and haze. An evening in
// the greens of the landing page's scene; the palette itself is in world.rs.

struct Scene {
  view: mat4x4<f32>,
  light: mat4x4<f32>,
  unview: mat4x4<f32>,
  eye: vec4<f32>, // w: seconds
  sun: vec4<f32>,
};
@group(0) @binding(0) var<uniform> scene: Scene;
@group(1) @binding(0) var shadow_map: texture_depth_2d;
@group(1) @binding(1) var shadow_sampler: sampler_comparison;

struct In {
  @location(0) pos: vec3<f32>,
  @location(1) normal: vec3<f32>,
  @location(2) color: vec3<f32>,
  @location(3) kind: f32,
  @location(4) m0: vec4<f32>,
  @location(5) m1: vec4<f32>,
  @location(6) m2: vec4<f32>,
  @location(7) m3: vec4<f32>,
  @location(8) tint: vec4<f32>,
};
struct Out {
  @builtin(position) clip: vec4<f32>,
  @location(0) world: vec3<f32>,
  @location(1) normal: vec3<f32>,
  @location(2) color: vec3<f32>,
  @location(3) @interpolate(flat) kind: f32,
};

@vertex fn vs(v: In) -> Out {
  let m = mat4x4<f32>(v.m0, v.m1, v.m2, v.m3);
  var o: Out;
  let p = m * vec4(v.pos, 1.0);
  o.world = p.xyz;
  o.clip = scene.view * p;
  o.normal = (m * vec4(v.normal, 0.0)).xyz;
  o.color = v.color * v.tint.rgb;
  o.kind = v.kind;
  return o;
}

@vertex fn vs_shadow(v: In) -> @builtin(position) vec4<f32> {
  let p = mat4x4<f32>(v.m0, v.m1, v.m2, v.m3) * vec4(v.pos, 1.0);
  let c = scene.light * p;
  // The sea and the clouds cast none.
  return select(c, vec4(0.0, 0.0, -1.0, 1.0), v.kind == 1.0 || v.kind == 3.0);
}

fn hash(p: vec2<f32>) -> f32 {
  var q = fract(vec3(p.xyx) * 0.1031);
  q += dot(q, q.yzx + 33.33);
  return fract((q.x + q.y) * q.z);
}
fn noise(p: vec2<f32>) -> f32 {
  let i = floor(p);
  let f = fract(p);
  let u = f * f * (3.0 - 2.0 * f);
  return mix(mix(hash(i), hash(i + vec2(1.0, 0.0)), u.x),
             mix(hash(i + vec2(0.0, 1.0)), hash(i + vec2(1.0, 1.0)), u.x), u.y);
}

fn sky(d: vec3<f32>) -> vec3<f32> {
  let up = max(d.y, 0.0);
  let s = max(dot(d, scene.sun.xyz), 0.0);
  var c = mix(vec3(0.048, 0.170, 0.125), vec3(0.005, 0.017, 0.013), pow(up, 0.42));
  c += vec3(0.50, 0.42, 0.26) * (0.10 * pow(s, 8.0) + 0.30 * pow(s, 70.0));
  return c + vec3(1.0, 0.95, 0.8) * smoothstep(0.9990, 0.9994, s) * 2.0;
}

fn lit(world: vec3<f32>, facing: f32) -> f32 {
  let p = scene.light * vec4(world, 1.0);
  let uv = p.xy * vec2(0.5, -0.5) + 0.5;
  let bias = 0.0007 + 0.0016 * (1.0 - facing);
  var sum = 0.0;
  for (var y = -1; y <= 1; y++) {
    for (var x = -1; x <= 1; x++) {
      let at = uv + vec2(f32(x), f32(y)) / 2048.0;
      sum += textureSampleCompareLevel(shadow_map, shadow_sampler, at, p.z - bias);
    }
  }
  let edge = max(abs(p.x), abs(p.y));
  return mix(sum / 9.0, 1.0, smoothstep(0.85, 0.98, edge));
}

fn sea(world: vec3<f32>, depth: f32, toward: vec3<f32>, far: f32) -> vec3<f32> {
  let t = scene.eye.w;
  // Slopes of a few moving layers of noise, fading out before they shimmer.
  var slope = vec2(0.0);
  var size = 9.0;
  var tall = 0.55;
  for (var i = 0; i < 4; i++) {
    let drift = vec2(cos(f32(i) * 1.9), sin(f32(i) * 1.9)) * t * (0.25 + 0.1 * f32(i));
    let p = world.xz / size + drift;
    let e = 0.15;
    let h = noise(p);
    let g = vec2(noise(p + vec2(e, 0.0)) - h, noise(p + vec2(0.0, e)) - h) / e;
    slope += g * tall * exp(-far / (size * 60.0));
    size *= 0.52;
    tall *= 0.62;
  }
  let n = normalize(vec3(-slope.x * 0.32, 1.0, -slope.y * 0.32));
  let fresnel = 0.03 + 0.97 * pow(1.0 - max(dot(n, toward), 0.0), 5.0);
  var r = reflect(-toward, n);
  r.y = abs(r.y);
  let clear = exp(-max(depth, 0.0) / 4.5);
  let body = mix(vec3(0.007, 0.036, 0.027), vec3(0.036, 0.17, 0.12), clear);
  var c = mix(body, sky(r), fresnel * 0.85);
  c += vec3(1.0, 0.85, 0.6) * pow(max(dot(r, scene.sun.xyz), 0.0), 300.0) * 0.4;
  // Foam where the waves run up the beach.
  let run = depth + 0.35 * sin(t * 0.8 + noise(world.xz / 14.0) * 9.0);
  let foam = smoothstep(1.25, 0.1, run) * smoothstep(0.35, 0.7, noise(world.xz / 1.6 + t * 0.25) + 0.35 * clear);
  return mix(c, vec3(0.34, 0.50, 0.44), foam * 0.7);
}

fn finish(c: vec3<f32>) -> vec4<f32> {
  let x = c * 0.72;
  let mapped = (x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14);
  return vec4(pow(clamp(mapped, vec3(0.0), vec3(1.0)), vec3(1.0 / 2.2)), 1.0);
}

@fragment fn fs(v: Out) -> @location(0) vec4<f32> {
  let gap = scene.eye.xyz - v.world;
  let far = length(gap);
  let toward = gap / far;
  var n = normalize(v.normal);
  // What you see of a solid always faces you, whichever way it was wound.
  n = select(n, -n, dot(n, toward) < 0.0);
  let sun = max(dot(n, scene.sun.xyz), 0.0);
  var c: vec3<f32>;
  if (v.kind == 1.0) {
    let shade = mix(0.72, 1.0, lit(v.world, 1.0));
    c = sea(v.world, v.color.r, toward, far) * shade;
  } else if (v.kind == 2.0) {
    c = v.color * (0.75 + 0.35 * sun);
  } else if (v.kind == 3.0) {
    c = mix(vec3(0.018, 0.070, 0.052), vec3(0.105, 0.21, 0.17), 0.45 + 0.35 * n.y + 0.3 * sun);
  } else {
    let bounce = mix(vec3(0.05, 0.08, 0.065), vec3(0.20, 0.32, 0.27), n.y * 0.5 + 0.5);
    c = v.color * (vec3(1.20, 1.10, 0.90) * sun * lit(v.world, sun) + bounce * 1.15);
  }
  let reach = select(1500.0, 3800.0, v.kind == 3.0);
  let haze = 1.0 - exp(-pow(far / reach, 1.6));
  let away = normalize(vec3(-toward.x, max(-toward.y, 0.02), -toward.z));
  return finish(mix(c, sky(away), haze));
}

struct SkyOut {
  @builtin(position) clip: vec4<f32>,
  @location(0) ndc: vec2<f32>,
};
@vertex fn vs_sky(@builtin(vertex_index) i: u32) -> SkyOut {
  let p = vec2(f32((i << 1u) & 2u), f32(i & 2u)) * 2.0 - 1.0;
  return SkyOut(vec4(p, 1.0, 1.0), p);
}
@fragment fn fs_sky(v: SkyOut) -> @location(0) vec4<f32> {
  let far = scene.unview * vec4(v.ndc, 1.0, 1.0);
  return finish(sky(normalize(far.xyz / far.w - scene.eye.xyz)));
}
