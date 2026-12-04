// WebGL2 背景渲染器：接管氛围层，失败则静默回退到 CSS 极光。
import { FRAG_SRC, VERT_SRC } from './shader'
import './backdrop.css'

const PREF_KEY = 'imhub.bg'
const MAX_DPR = 1.5
const FRAME_MS = 1000 / 30

function wanted(): boolean {
  const forced = new URLSearchParams(location.search).get('bg')
  if (forced === 'off') {
    try {
      localStorage.setItem(PREF_KEY, 'off')
    } catch {
      /* 隐私模式忽略 */
    }
    return false
  }
  if (forced === 'gpu' || forced === 'on') {
    try {
      localStorage.setItem(PREF_KEY, 'gpu')
    } catch {
      /* 忽略 */
    }
    return true
  }
  try {
    return localStorage.getItem(PREF_KEY) !== 'off'
  } catch {
    return true
  }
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
  if (typeof window === 'undefined' || !wanted()) return
  if (window.matchMedia('(prefers-reduced-motion: reduce)').matches) return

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
    powerPreference: 'low-power',
  })
  if (!gl) return

  const prog = link(gl)
  if (!prog) return

  const uRes = gl.getUniformLocation(prog, 'u_res')
  const uTime = gl.getUniformLocation(prog, 'u_time')
  const uMotion = gl.getUniformLocation(prog, 'u_motion')

  gl.useProgram(prog)
  gl.bindVertexArray(gl.createVertexArray())

  document.body.prepend(canvas)

  let raf = 0
  let running = false
  let visible = document.visibilityState === 'visible'
  let lastPaint = 0
  const t0 = performance.now()

  function resize() {
    const dpr = Math.min(window.devicePixelRatio || 1, MAX_DPR)
    const w = Math.max(1, Math.floor(window.innerWidth * dpr))
    const h = Math.max(1, Math.floor(window.innerHeight * dpr))
    if (canvas.width === w && canvas.height === h) return
    canvas.width = w
    canvas.height = h
    gl!.viewport(0, 0, w, h)
  }

  function paint(now: number) {
    if (now - lastPaint < FRAME_MS) return
    lastPaint = now
    resize()
    gl!.uniform2f(uRes, canvas.width, canvas.height)
    gl!.uniform1f(uTime, (now - t0) / 1000)
    gl!.uniform1f(uMotion, 1)
    gl!.drawArrays(gl!.TRIANGLES, 0, 3)
  }

  function loop(now: number) {
    if (!running) return
    raf = requestAnimationFrame(loop)
    if (!visible) return
    paint(now)
  }

  function start() {
    if (running) return
    running = true
    document.documentElement.dataset.bg = 'gpu'
    resize()
    // 先画一帧，避免首帧空白
    paint(performance.now())
    raf = requestAnimationFrame(loop)
  }

  function stop() {
    running = false
    if (raf) cancelAnimationFrame(raf)
    raf = 0
    delete document.documentElement.dataset.bg
  }

  document.addEventListener('visibilitychange', () => {
    if (document.visibilityState === 'hidden') {
      running = false
      if (raf) cancelAnimationFrame(raf)
      raf = 0
    } else if (!running) {
      running = true
      visible = true
      raf = requestAnimationFrame(loop)
    }
    visible = document.visibilityState === 'visible'
  })

  window.addEventListener('resize', resize)
  canvas.addEventListener('webglcontextlost', (e) => {
    e.preventDefault()
    stop()
    document.documentElement.dataset.bg = ''
  })
  canvas.addEventListener('webglcontextrestored', () => start())

  start()
}
