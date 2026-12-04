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
function cycleTheme() {
  theme.value = THEMES[(THEMES.indexOf(theme.value) + 1) % THEMES.length]
  applyTheme(theme.value)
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
      class="btn fixed bottom-3 right-3 z-20 px-3 py-1.5 text-[12px]"
      type="button"
      @click="cycleTheme"
    >
      外观：{{ themeLabel }}
    </button>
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
