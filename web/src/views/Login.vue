<script setup lang="ts">
import { computed, ref } from 'vue'
import { applyTheme, readTheme, type Theme } from '../theme'
import { useRouter } from 'vue-router'
import { api, setToken } from '../api'

const router = useRouter()
const token = ref('')
const err = ref('')
const busy = ref(false)

// 登录页是 bare 布局（没有侧栏），主题入口必须自带一个，
// 否则用户停在登录页时根本找不到深浅切换。
const THEMES: Theme[] = ['system', 'light', 'dark']
const theme = ref<Theme>(readTheme())
const themeLabel = computed(
  () => ({ system: '跟随系统', light: '浅色', dark: '深色' })[theme.value],
)
const toastShow = ref(false)
let toastTimer: number | undefined

// 三态循环里 system 与当前系统一致时点了「没变化」，用户会以为按钮失灵，
// 所以每次切换都在钮左边浮出一次状态名。
function flashLabel() {
  toastShow.value = true
  window.clearTimeout(toastTimer)
  toastTimer = window.setTimeout(() => {
    toastShow.value = false
  }, 1200)
}

function cycleTheme() {
  try {
    navigator.vibrate?.(8)
  } catch {
    /* 桌面或不支持振动的浏览器忽略 */
  }
  theme.value = THEMES[(THEMES.indexOf(theme.value) + 1) % THEMES.length]
  applyTheme(theme.value)
  flashLabel()
}

async function submit() {
  const t = token.value.trim()
  if (!t) {
    err.value = '请填写访问令牌'
    return
  }
  busy.value = true
  err.value = ''
  setToken(t)
  try {
    await api.status()
    router.push('/inbox')
  } catch (e: any) {
    setToken('')
    err.value = e?.message || '登录失败'
  } finally {
    busy.value = false
  }
}
</script>

<template>
  <div class="relative z-10 grid min-h-dvh place-items-center p-6">
    <button
      class="glass glass-clear glass-hover theme-fab"
      type="button"
      @click="cycleTheme"
    >
      <svg v-if="theme === 'light'" class="h-4 w-4 shrink-0" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" aria-hidden="true">
              <circle cx="12" cy="12" r="4" />
              <path d="M12 2.6v2.2M12 19.2v2.2M2.6 12h2.2M19.2 12h2.2M5.4 5.4l1.6 1.6M17 17l1.6 1.6M18.6 5.4L17 7M7 17l-1.6 1.6" />
            </svg>
      <svg v-else-if="theme === 'dark'" class="h-4 w-4 shrink-0" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
              <path d="M20.4 14.6A8.6 8.6 0 1 1 9.4 3.6a6.9 6.9 0 0 0 11 11Z" />
            </svg>
      <svg v-else class="h-4 w-4 shrink-0" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
              <rect x="3" y="4.4" width="18" height="12" rx="2.2" />
              <path d="M9 20.2h6M12 16.6v3.6" />
            </svg>
      <span class="sr-only">外观：{{ themeLabel }}</span>
    </button>
    <span v-if="toastShow" class="fab-toast">{{ themeLabel }}</span>
    <div class="glass w-full max-w-sm p-6">
      <div class="mb-6 flex items-center gap-3">
        <div
          class="grid h-11 w-11 place-items-center rounded-2xl text-base font-bold text-[var(--accent-ink)]"
          style="background: linear-gradient(135deg, var(--accent), var(--accent-alt))"
        >
          ih
        </div>
        <div>
          <h1 class="text-lg font-semibold tracking-tight">im-hub</h1>
          <p class="text-[12px] muted">QQ / 微信消息中枢</p>
        </div>
      </div>

      <form class="space-y-3" @submit.prevent="submit">
        <label class="block text-[12px] muted" for="token">访问令牌</label>
        <input
          id="token"
          v-model="token"
          class="field font-mono"
          type="password"
          autocomplete="current-password"
          placeholder="粘贴服务器面板令牌"
        />
        <p v-if="err" class="text-[12px]" style="color: var(--danger)">{{ err }}</p>
        <button class="btn btn-primary w-full" :disabled="busy" type="submit">
          {{ busy ? '验证中…' : '进入' }}
        </button>
      </form>

      <p class="mt-5 text-[11px] leading-5 muted">
        令牌位于服务器 <code class="font-mono">/etc/im-hub/config.toml</code> 的
        <code class="font-mono">server.token</code>。
      </p>
    </div>
  </div>
</template>
