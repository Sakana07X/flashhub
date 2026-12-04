// WebGL2 背景渲染器：接管氛围层，失败则静默回退到 CSS 极光。
// 刷新率：默认每帧渲染（跟着设备刷新率跑）；?bg=eco 省电（DPR 1 + 30fps）。
import { FRAG_SRC, PALETTE, VERT_SRC } from './shader'
import './backdrop.css'

const PREF_KEY = 'imhub.bg'
const ECO_KEY = 'imhub.bg.eco'
const MAX_DPR = 2
const ECO_FRAME_MS = 1000 / 30

type Mode = 'off' | 'gpu' | 'eco'

function readMode(): Mode {
  const forced = new URLSearchParams(location.search).get('bg')
  if (forced === 'off') {
    try {
      localStorage.setItem(PREF_KEY, 'off')
    } catch {
      /* 隐私模式忽略 */
    }
    return 'off'
  }
  if (forced === 'eco') {
    try {
      localStorage.setItem(PREF_KEY, 'gpu')
      localStorage.setItem(ECO_KEY, '1')
    } catch {
      /* 忽略 */
    }
    return 'eco'
  }
  if (forced === 'gpu' || forced === 'on') {
    try {
      localStorage.setItem(PREF_KEY, 'gpu')
      localStorage.setItem(ECO_KEY, '0')
    } catch {
      /* 忽略 */
    }
    return 'gpu'
  }
  try {
    if (localStorage.getItem(PREF_KEY) === 'off') return 'off'
    const stored = localStorage.getItem(ECO_KEY)
    if (stored === '1') return 'eco'
    if (stored === '0') return 'gpu'
  } catch {
    /* 隐私模式落到自动判断 */
  }
  // 手机上满帧 WebGL 叠着每张卡片的 backdrop-filter，长页面会掉帧到滚动不跟手；
  // 触屏设备默认降到 DPR 1 + 30fps。极光是慢速漂移，30fps 看不出差别。
  const coarse = window.matchMedia('(pointer: coarse)').matches
  return coarse || window.innerWidth <= 560 ? 'eco' : 'gpu'
}

function compile(gl: WebGL2RenderingContext, type: number, src: string): WebGLShader | null {
  const sh = gl.createShader(type)
  if (!sh) return null
  gl.shaderSource(sh, src)
  gl.compileShader(sh)
  if (!gl.getShaderParameter(sh, gl.COMPILE_STATUS)) {
    console.warn('[im-hub] shader 编译失败', gl.getShaderInfoLog(sh))
    gl.deleteShader(sh)
    return null
  }
  return sh
}

function link(gl: WebGL2RenderingContext): WebGLProgram | null {
  const vs = compile(gl, gl.VERTEX_SHADER, VERT_SRC)
  const fs = compile(gl, gl.FRAGMENT_SHADER, FRAG_SRC)
  if (!vs || !fs) return null
  const prog = gl.createProgram()
  if (!prog) return null
  gl.attachShader(prog, vs)
  gl.attachShader(prog, fs)
  gl.linkProgram(prog)
  gl.deleteShader(vs)
  gl.deleteShader(fs)
  if (!gl.getProgramParameter(prog, gl.LINK_STATUS)) {
    console.warn('[im-hub] program 链接失败', gl.getProgramInfoLog(prog))
    gl.deleteProgram(prog)
    return null
  }
  return prog
}

export function installBackdrop(): void {
  if (typeof window === 'undefined') return
  const mode = readMode()
  if (mode === 'off') return
  if (window.matchMedia('(prefers-reduced-motion: reduce)').matches) return

  const eco = mode === 'eco'
  const canvas = document.createElement('canvas')
  canvas.className = 'gpu-backdrop'
  canvas.setAttribute('aria-hidden', 'true')

  const gl = canvas.getContext('webgl2', {
    alpha: false,
    antialias: false,
    depth: false,
    stencil: false,
    premultipliedAlpha: false,
    preserveDrawingBuffer: false,
  })
  if (!gl) return

  const prog = link(gl)
  if (!prog) return

  const uRes = gl.getUniformLocation(prog, 'u_res')
  const uTime = gl.getUniformLocation(prog, 'u_time')
  const uMotion = gl.getUniformLocation(prog, 'u_motion')
  const uLight = gl.getUniformLocation(prog, 'u_light')
  const uBase = gl.getUniformLocation(prog, 'u_base')
  const uC1 = gl.getUniformLocation(prog, 'u_c1')
  const uC2 = gl.getUniformLocation(prog, 'u_c2')
  const uC3 = gl.getUniformLocation(prog, 'u_c3')

  gl.useProgram(prog)
  gl.bindVertexArray(gl.createVertexArray())

  document.body.prepend(canvas)

  let raf = 0
  let running = false
  let lastPaint = 0
  let theme: 'light' | 'dark' = document.documentElement.dataset.theme === 'light' ? 'light' : 'dark'
  const t0 = performance.now()

  function pushPalette() {
    const p = PALETTE[theme]
    gl!.uniform1f(uLight, theme === 'light' ? 1 : 0)
    gl!.uniform3f(uBase, p.base[0], p.base[1], p.base[2])
    gl!.uniform3f(uC1, p.c1[0], p.c1[1], p.c1[2])
    gl!.uniform3f(uC2, p.c2[0], p.c2[1], p.c2[2])
    gl!.uniform3f(uC3, p.c3[0], p.c3[1], p.c3[2])
  }
  pushPalette()

  // 主题切换（含系统深浅变化）时换调色板，不重建上下文
  const themeObserver = new MutationObserver(() => {
    const next = document.documentElement.dataset.theme === 'light' ? 'light' : 'dark'
    if (next === theme) return
    theme = next
    pushPalette()
  })
  themeObserver.observe(document.documentElement, { attributes: true, attributeFilter: ['data-theme'] })

  function resize() {
    // 用布局尺寸而不是 window.innerWidth：移动端地址栏收放时二者会错位，旧版因此拉伸/撕裂
    const cw = canvas.clientWidth || window.innerWidth
    const ch = canvas.clientHeight || window.innerHeight
    const cap = eco ? 1 : MAX_DPR
    const dpr = Math.min(window.devicePixelRatio || 1, cap)
    const w = Math.max(1, Math.round(cw * dpr))
    const h = Math.max(1, Math.round(ch * dpr))
    if (canvas.width === w && canvas.height === h) return
    canvas.width = w
    canvas.height = h
    gl!.viewport(0, 0, w, h)
  }

  function paint(now: number) {
    if (eco && now - lastPaint < ECO_FRAME_MS) return
    lastPaint = now
    gl!.uniform2f(uRes, canvas.width, canvas.height)
    gl!.uniform1f(uTime, (now - t0) / 1000)
    gl!.uniform1f(uMotion, 1)
    gl!.drawArrays(gl!.TRIANGLES, 0, 3)
  }

  function loop(now: number) {
    if (!running) return
    raf = requestAnimationFrame(loop)
    if (document.visibilityState !== 'visible') return
    paint(now)
  }

  function start() {
    if (running) return
    running = true
    resize()
    document.documentElement.dataset.bg = 'gpu'
    raf = requestAnimationFrame(loop)
  }

  function stop() {
    running = false
    cancelAnimationFrame(raf)
  }

  start()

  // 尺寸变化：ResizeObserver + 可视视口（iOS 地址栏）双保险，100ms 去抖避免频繁重建缓冲
  let rt = 0
  const onResize = () => {
    window.clearTimeout(rt)
    rt = window.setTimeout(() => {
      if (!running) return
      resize()
      paint(performance.now())
    }, 100)
  }
  try {
    new ResizeObserver(onResize).observe(canvas)
  } catch {
    window.addEventListener('resize', onResize, { passive: true })
  }
  window.visualViewport?.addEventListener('resize', onResize, { passive: true })
  window.addEventListener('orientationchange', onResize, { passive: true })

  document.addEventListener('visibilitychange', () => {
    if (document.visibilityState === 'visible') start()
    else stop()
  })

  canvas.addEventListener('webglcontextlost', (e) => {
    e.preventDefault()
    stop()
    delete document.documentElement.dataset.bg
  })
  canvas.addEventListener('webglcontextrestored', () => {
    start()
  })
}
