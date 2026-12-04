// WebGL2 全屏背景：域扭曲 fbm 极光。
// 只接管"背景氛围"这一层，文字/表格/表单仍在 DOM（可访问性、输入法、翻译、查找都不受影响）。
// 注意：所有 smoothstep 都按 edge0 < edge1 书写，反向用法（smoothstep(high, low, x)）在 GLSL 里是未定义行为，
// 桌面 GPU 多数容错、移动 GPU（Mali/Adreno/Apple）会退化成硬边——这正是旧版手机上"切割感"的来源。

export const VERT_SRC = `#version 300 es
void main() {
  vec2 p = vec2(float((gl_VertexID << 1) & 2), float(gl_VertexID & 2));
  gl_Position = vec4(p * 2.0 - 1.0, 0.0, 1.0);
}
`

export const FRAG_SRC = `#version 300 es
precision highp float;
precision highp int;

uniform vec2 u_res;
uniform float u_time;
uniform float u_motion;
uniform float u_light;   // 0 暗 / 1 亮
uniform vec3 u_base;
uniform vec3 u_c1;
uniform vec3 u_c2;
uniform vec3 u_c3;

out vec4 fragColor;

uint uhash(uint x) {
  x ^= x >> 16u;
  x *= 0x7feb352du;
  x ^= x >> 15u;
  x *= 0x846ca68bu;
  x ^= x >> 16u;
  return x;
}

float hash21(vec2 p) {
  ivec2 i = ivec2(floor(p));
  uint h = uhash(uint(i.x) * 1597334677u ^ uhash(uint(i.y) * 0x9e3779b9u));
  return float(h & 0x00ffffffu) / 16777215.0;
}

float vnoise(vec2 p) {
  vec2 i = floor(p);
  vec2 f = fract(p);
  f = f * f * (3.0 - 2.0 * f);
  float a = hash21(i);
  float b = hash21(i + vec2(1.0, 0.0));
  float c = hash21(i + vec2(0.0, 1.0));
  float d = hash21(i + vec2(1.0, 1.0));
  return mix(mix(a, b, f.x), mix(c, d, f.x), f.y);
}

float fbm(vec2 p) {
  float v = 0.0;
  float a = 0.5;
  for (int i = 0; i < 4; i++) {
    v += a * vnoise(p);
    p = p * 2.03 + vec2(11.3, 7.7);
    a *= 0.5;
  }
  return v;
}

void main() {
  vec2 uv = gl_FragCoord.xy / u_res;
  float aspect = u_res.x / max(u_res.y, 1.0);

  // 用 aspect 修正坐标：竖屏/横屏图案比例一致，不拉伸。旧版按 min(w,h) 归一，竖屏下把晕影挤到画面中段。
  vec2 p = (uv - 0.5) * vec2(aspect, 1.0);
  float t = u_time * u_motion;

  // 两级域扭曲：让极光流动起来，而不是一团静止的色块
  vec2 q = vec2(
    fbm(p * 1.25 + vec2(0.0, t * 0.100)),
    fbm(p * 1.25 + vec2(5.2, -t * 0.075))
  );
  vec2 r = vec2(
    fbm(p * 1.55 + 2.4 * q + vec2(1.7, 9.2) + t * 0.045),
    fbm(p * 1.55 + 2.4 * q + vec2(8.3, 2.8) - t * 0.038)
  );
  float f = fbm(p * 1.35 + 2.0 * r);

  // 三层强度拉开层次，否则整体糊成一片"不明显"
  float a1 = smoothstep(0.20, 0.98, f) * 0.95;
  float a2 = smoothstep(0.05, 0.95, q.x) * 0.55;
  float a3 = smoothstep(0.15, 0.96, r.y) * 0.45;

  // 椭圆晕影：宽过渡、全程正向 smoothstep，边缘不再出现硬环
  float d = length((uv - 0.5) * vec2(1.0, 0.86)) * 2.0;
  float center = 1.0 - smoothstep(0.05, 0.90, d);

  vec3 col;
  if (u_light > 0.5) {
    // 浅色背景必须留够颜色，玻璃才有东西可折射——
    // 上一版背景几乎全白，玻璃再透明也只能显示成一张白纸。
    col = u_base;
    col = mix(col, u_c1, clamp(a1 * 0.88, 0.0, 0.90));
    col = mix(col, u_c2, clamp(a2 * 0.72, 0.0, 0.78));
    col = mix(col, u_c3, clamp(a3 * 0.55, 0.0, 0.66));
    col = mix(col, vec3(0.988, 0.991, 0.998), center * 0.30);
    col *= mix(1.0, 0.93, smoothstep(0.72, 1.24, d));
  } else {
    col = u_base;
    col += u_c1 * a1 * (0.42 + 0.58 * smoothstep(-0.75, 0.65, p.y + 0.25));
    col += u_c2 * a2 * (0.50 + 0.50 * (1.0 - smoothstep(-0.70, 0.90, p.x)));
    col += u_c3 * a3 * (1.0 - smoothstep(-0.60, 0.80, p.y));
    // 中心略压暗给内容让路，但比旧版亮一档，极光才看得出来
    col *= mix(1.06, 0.66, smoothstep(0.10, 1.28, d));
  }

  // 极轻颗粒压色带（亮色下更轻，避免脏）
  float g = hash21(gl_FragCoord.xy + fract(u_time) * 64.0) - 0.5;
  col += g * (u_light > 0.5 ? 0.006 : 0.010);

  fragColor = vec4(col, 1.0);
}
`

export type Palette = {
  base: [number, number, number]
  c1: [number, number, number]
  c2: [number, number, number]
  c3: [number, number, number]
}

export const PALETTE: Record<'dark' | 'light', Palette> = {
  dark: {
    base: [0.039, 0.043, 0.059],
    c1: [0.486, 0.424, 1.0],
    c2: [0.133, 0.827, 0.933],
    c3: [0.925, 0.282, 0.6],
  },
  light: {
    base: [0.902, 0.914, 0.941],
    c1: [0.486, 0.424, 1.0],
    c2: [0.055, 0.576, 0.678],
    c3: [0.804, 0.224, 0.522],
  },
}
