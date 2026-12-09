import { computed, ref } from 'vue'
import { setDesktopWindowTheme } from './desktop'

// 深浅模式：三态（system / light / dark），落 localStorage，首屏由 index.html 内联脚本先套一次防闪。
export type Theme = 'system' | 'light' | 'dark'

/** 全局当前选择：侧栏、登录页、设置页共用这一份，在哪切都一样 */
export const themeState = ref<Theme>(readTheme())

const KEY = 'flashhub.theme'
const MQ = '(prefers-color-scheme: light)'

export function readTheme(): Theme {
  // ?theme=light|dark|system 一次性覆盖（手机上不必翻设置，直接分享链接即可）
  try {
    const q = new URLSearchParams(location.search).get('theme')
    if (q === 'light' || q === 'dark' || q === 'system') {
      if (q === 'system') localStorage.removeItem(KEY)
      else localStorage.setItem(KEY, q)
      return q
    }
  } catch {
    /* 忽略 */
  }
  try {
    const v = localStorage.getItem(KEY)
    if (v === 'light' || v === 'dark') return v
  } catch {
    /* 隐私模式忽略 */
  }
  return 'system'
}

export function resolveTheme(t: Theme): 'light' | 'dark' {
  if (t !== 'system') return t
  try {
    return window.matchMedia(MQ).matches ? 'light' : 'dark'
  } catch {
    return 'dark'
  }
}

function paint(t: Theme): void {
  const root = document.documentElement
  const v = resolveTheme(t)
  root.dataset.theme = v
  root.style.colorScheme = v
  const meta = document.querySelector('meta[name="theme-color"]')
  if (meta) meta.setAttribute('content', v === 'light' ? '#EEF1F7' : '#0A0B0F')
  void setDesktopWindowTheme(t === 'system' ? 'system' : v)
}

/** 切换并落盘；所有入口都走这里，视图里的选择状态会一起变 */
export function setTheme(t: Theme): void {
  themeState.value = t
  applyTheme(t)
}

export function applyTheme(t: Theme): void {
  try {
    if (t === 'system') localStorage.removeItem(KEY)
    else localStorage.setItem(KEY, t)
  } catch {
    /* 忽略 */
  }
  paint(t)
}

/** 三态循环：跟随系统 → 浅色 → 深色。侧栏、顶栏、登录页共用这一处 */
export function cycleTheme(): void {
  const order: Theme[] = ['system', 'light', 'dark']
  setTheme(order[(order.indexOf(themeState.value) + 1) % order.length])
}

/** 当前选择的中文名，完整文案与 aria-label 共用 */
export const themeLabel = computed(
  () => ({ system: '跟随系统', light: '浅色', dark: '深色' })[themeState.value],
)

/** 紧凑双字文案，供侧栏底部双列工具条使用 */
export const themeShortLabel = computed(
  () => ({ system: '自动', light: '浅色', dark: '深色' })[themeState.value],
)

let watching = false

/** 启动时套用已存主题，并在 system 模式下跟随系统切换。返回当前选择。 */
export function installTheme(): Theme {
  const t = readTheme()
  paint(t)
  if (!watching) {
    watching = true
    try {
      window.matchMedia(MQ).addEventListener('change', () => {
        if (readTheme() === 'system') paint('system')
      })
    } catch {
      /* 老 Safari 不认 addEventListener 时忽略，下次启动仍会套用 */
    }
  }
  return t
}
