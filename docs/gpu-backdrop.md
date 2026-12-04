# WebGL2 背景渲染（M8g）

状态：已实现并上线 18447。

## 1. 边界：接管什么、不接管什么

**接管**：整个背景氛围层（极光、流动纹理、颗粒）。原来由三层 CSS `radial-gradient` + `@keyframes` 位移绘制，现在由一个固定满屏的 WebGL2 canvas 逐帧渲染。

**不接管**：文字、表格、表单、按钮、图标。这些继续留在 DOM —— 不是因为偷懒，而是因为把它们画进 canvas 会同时丢掉文本选择、复制、读屏、输入法、浏览器翻译、页面内查找和 Ctrl+F。业界没有一个成熟后台面板这么干。

所以「用 WebGL2 全面接管」的正确落点是：**视觉背景 100% 由 GPU 出，DOM 只剩内容层与交互层**（此前 CSS 极光负责的那一层已被完全替换）。

## 2. 文件与职责

| 文件 | 职责 |
|---|---|
| `web/src/gpu/shader.ts` | 顶点/片元着色器源码（GLSL ES 3.00，内联字符串，无外部依赖） |
| `web/src/gpu/backdrop.ts` | 上下文创建、程序编译链接、尺寸与 DPR 管理、30fps 节流、可见性停帧、降级 |
| `web/src/gpu/backdrop.css` | canvas 定位、被接管时隐藏 `.aurora`、reduced-motion 兜底 |

`web/src/main.ts` 在挂载后调用一次 `installBackdrop()`；失败静默返回，界面照常。

## 3. 着色器

- 全屏三角形（`gl_VertexID` 生成，无 VBO），一次 `drawArrays(TRIANGLES, 0, 3)`。
- 两级域扭曲：`q = fbm(p + t)` → `r = fbm(p + 2.4q + t)` → `f = fbm(p + 2.0r)`，每级 4 个 octave 的 value noise（`hash21` + smoothstep 插值）。这是「流体极光」而不是「三团渐变」的关键。
- 颜色直接取设计令牌：底 `#0A0B0F`、紫 `#7C6CFF`、青 `#22D3EE`、粉 `#EC4899`，与 `design/tokens.json` 同源。
- 中心区压暗（`smoothstep` 衰减 + `mix(0.48, 1.0, vig)`），保证玻璃卡片上的文字对比度仍 ≥ 4.5:1。
- 极轻颗粒（`hash21(gl_FragCoord) * 0.010`）用于压掉大面积渐变的色带。

## 4. 降级链（四级）

| 条件 | 行为 |
|---|---|
| `prefers-reduced-motion: reduce` | 不创建 canvas，走 CSS 静态渐变（CSS 侧动效已全部关闭） |
| `navigator` 无 `webgl2` 上下文 | 走 CSS 极光 |
| shader 编译 / program 链接失败 | 打印 warn 后走 CSS 极光 |
| `webglcontextlost` | `preventDefault()` → 移除 `data-bg` → CSS 极光接管；`contextrestored` 后可重新启动 |

用户可在 URL 上加 `?bg=off` 永久关闭（写 `localStorage.imhub.bg=off`），`?bg=gpu` 重新打开。

## 5. 性能与省电

- **30fps 上限**：`now - lastPaint < 1000/30` 直接跳过，极光是慢效果，60fps 纯浪费电。
- **DPR 上限 1.5**：背景无需像素级锐利，1080p 屏只按 1.5 倍渲染，省一半填充率。
- **页面隐藏即停**：`visibilitychange` → `cancelAnimationFrame`，后台标签页 0 帧、0 GPU 占用。
- **`powerPreference: 'low-power'`**：笔记本双显卡时优先集显，不唤醒独显。
- 无 `preserveDrawingBuffer`、无深度/模板缓冲、无抗锯齿（全屏渐变不需要）。

## 6. 验收与已知限制

- 桌面 Chrome/Edge：`html[data-bg="gpu"]` 出现，`.aurora` 被隐藏，背景为流动纹理。
- 关闭 GPU（`?bg=off`）：退回 CSS 三团渐变，视觉可接受，说明降级可用。
- 系统开启「减少动态效果」：不创建 canvas，页面完全静止。
- **限制**：移动端默认也启用；若发现 iOS Safari 长时间停留发热明显，后续可加「移动端默认关」的开关（当前留了 `?bg=off` 手动关）。
- **限制**：`backdrop-filter` 的玻璃卡片会采样 canvas，若某些安卓机型合成层过多导致掉帧，同样用 `?bg=off` 回退。

## 7. 规范来源

| 来源 | 采用情况 |
|---|---|
| ui-ux-pro-max | style id `glassmorphism`（沿用既定令牌，不改造型） |
| modern-web-guidance `efficient-background-processing` | 采用：`content-visibility` 思路 + 可见性驱动停帧 |
| modern-web-guidance `apply-webgl-shaders` | **未采用**：该 guide 绑定 canvas-html Origin Trial 实验 API，这里用标准 WebGL2，不需要实验开关 |
| modern-web-guidance `expose-canvas-content-to-browser-features` | 不适用：背景 canvas 是装饰层，已 `aria-hidden="true"`，不承载语义 |

## 8. 后续可选

- 把着色器参数（强度/速度/配色）暴露到设置页，写入 `settings` 表，无需改代码调氛围。
- 若将来要做 3D 消息星系或万点级图表，再引入 WebGPU compute；届时复用同一套「装饰层 canvas + DOM 内容层」结构。
