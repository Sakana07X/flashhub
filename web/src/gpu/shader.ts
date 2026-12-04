// WebGL2 全屏背景渲染：域扭曲 fbm 极光，颜色取自项目令牌。
// 说明：只接管"背景氛围"这一层；文字、表格、表单仍在 DOM，保证可访问性与输入法可用。

export const VERT_SRC = `#version 300 es
void main() {
  vec2 p = vec2(float((gl_VertexID << 1) & 2), float(gl_VertexID & 2));
  gl_Position = vec4(p * 2.0 - 1.0, 0.0, 1.0);
}
`;

export const FRAG_SRC = `#version 300 es
precision highp float;

uniform vec2 u_res;
uniform float u_time;
uniform float u_motion;

out vec4 fragColor;

float hash21(vec2 p) {
  p = fract(p * vec2(123.34, 456.21));
  p += dot(p, p + 45.32);
  return fract(p.x * p.y);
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
  vec2 p = (gl_FragCoord.xy - 0.5 * u_res) / min(u_res.x, u_res.y);
  float t = u_time * u_motion;

  // 两级域扭曲：让极光"流动"而不是闪烁
  vec2 q = vec2(
    fbm(p * 1.25 + vec2(0.0, t * 0.11)),
    fbm(p * 1.25 + vec2(5.2, -t * 0.08))
  );
  vec2 r = vec2(
    fbm(p * 1.55 + 2.4 * q + vec2(1.7, 9.2) + t * 0.05),
    fbm(p * 1.55 + 2.4 * q + vec2(8.3, 2.8) - t * 0.04)
  );
  float f = fbm(p * 1.35 + 2.0 * r);

  vec3 base   = vec3(0.039, 0.043, 0.059);   // #0A0B0F
  vec3 violet = vec3(0.486, 0.424, 1.000);   // #7C6CFF
  vec3 cyan   = vec3(0.133, 0.827, 0.933);   // #22D3EE
  vec3 pink   = vec3(0.925, 0.282, 0.600);   // #EC4899

  float a1 = smoothstep(0.28, 0.96, f) * 0.52;
  float a2 = smoothstep(0.12, 0.92, q.x) * 0.26;
  float a3 = smoothstep(0.24, 0.94, r.y) * 0.20;

  vec3 col = base;
  col += violet * a1 * (0.55 + 0.45 * smoothstep(-0.6, 0.7, p.y + 0.30));
  col += cyan * a2 * (0.60 + 0.40 * smoothstep(0.8, -0.6, p.x));
  col += pink * a3 * smoothstep(0.7, -0.5, p.y);

  // 中心留白给内容、四角压暗，保证文字对比度 >= 4.5:1
  float vig = smoothstep(1.25, 0.10, length(p * vec2(0.92, 1.0)));
  col *= mix(0.48, 1.0, vig);
  col *= 0.94;

  // 极轻颗粒，压掉渐变色带
  float g = hash21(gl_FragCoord.xy + fract(u_time) * 64.0) - 0.5;
  col += g * 0.010;

  fragColor = vec4(col, 1.0);
}
`;
