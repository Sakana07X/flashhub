<script setup lang="ts">
import { computed, ref } from 'vue'
import { KeyRound, Server, Smartphone } from 'lucide-vue-next'
import { useRouter } from 'vue-router'
import { api, setToken } from '../api'
import { isTauriEnv, openServerSetup } from '../desktop'
import { setTheme, themeState as theme, type Theme } from '../theme'

type LoginMode = 'pair' | 'token'

const router = useRouter()
const tauriDesktop = isTauriEnv()
const mode = ref<LoginMode>('pair')
const pairTabEl = ref<HTMLButtonElement | null>(null)
const tokenTabEl = ref<HTMLButtonElement | null>(null)

const pairCode = ref('')
const deviceName = ref('')
const token = ref('')
const err = ref('')
const busy = ref(false)

// 登录页是 bare 布局（没有侧栏），主题入口必须自带一个，
// 否则用户停在登录页时根本找不到深浅切换。
const THEMES: Theme[] = ['system', 'light', 'dark']
const themeLabel = computed(
  () => ({ system: '跟随系统', light: '浅色', dark: '深色' })[theme.value],
)
function cycleTheme() {
  setTheme(THEMES[(THEMES.indexOf(theme.value) + 1) % THEMES.length])
}

function selectMode(next: LoginMode, focusTab = false) {
  if (mode.value !== next) {
    mode.value = next
    err.value = ''
  }
  if (focusTab) {
    const el = next === 'pair' ? pairTabEl.value : tokenTabEl.value
    el?.focus()
  }
}

function onTabKeydown(e: KeyboardEvent) {
  if (e.key === 'ArrowRight' || e.key === 'ArrowLeft') {
    e.preventDefault()
    selectMode(mode.value === 'pair' ? 'token' : 'pair', true)
  } else if (e.key === 'Home') {
    e.preventDefault()
    selectMode('pair', true)
  } else if (e.key === 'End') {
    e.preventDefault()
    selectMode('token', true)
  }
}

function onPairCodeInput(e: Event) {
  const input = e.target as HTMLInputElement
  const digits = input.value.replace(/\D+/g, '').slice(0, 6)
  pairCode.value = digits
  if (input.value !== digits) {
    input.value = digits
  }
}

async function settleSessionSync(syncPromise: Promise<void>) {
  if (!tauriDesktop) return
  await Promise.race([
    syncPromise,
    new Promise<void>((resolve) => window.setTimeout(resolve, 300)),
  ])
}

async function submitPair() {
  const code = pairCode.value.replace(/\D+/g, '').slice(0, 6)
  pairCode.value = code
  if (code.length !== 6) {
    err.value = '请输入 6 位数字配对码'
    return
  }
  busy.value = true
  err.value = ''
  try {
    const res = await api.claimPairCode(code, deviceName.value.trim() || undefined)
    const syncPromise = setToken(res.token, { syncCollector: res.can_collect === true })
    await settleSessionSync(syncPromise)
    router.push('/app/feed')
  } catch (e: any) {
    err.value = e?.message || '配对失败，请检查配对码'
  } finally {
    busy.value = false
  }
}

async function submitToken() {
  const t = token.value.trim()
  if (!t) {
    err.value = '请填写访问令牌'
    return
  }
  busy.value = true
  err.value = ''
  void setToken(t, { syncCollector: 'defer' })
  try {
    const st = await api.status()
    const allowed = st.auth?.can_collect !== false
    const syncPromise = setToken(t, { syncCollector: allowed })
    await settleSessionSync(syncPromise)
    router.push('/app/feed')
  } catch (e: any) {
    void setToken('')
    err.value = e?.message || '登录失败'
  } finally {
    busy.value = false
  }
}
</script>

<template>
  <div class="relative z-10 grid min-h-[calc(100dvh-var(--titlebar-h,0px))] place-items-center p-6">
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

    <div class="glass w-full max-w-sm p-6">
      <div class="mb-5 flex items-center gap-3">
        <img
          src="/icon-192.png?v=4"
          alt=""
          class="h-11 w-11 shrink-0 rounded-2xl"
        />
        <div class="min-w-0">
          <h1 class="text-lg font-semibold tracking-tight">FlashHub</h1>
          <p class="text-[12px] muted">QQ / 微信消息中枢</p>
        </div>
      </div>

      <div
        class="tab-list mb-5"
        role="tablist"
        aria-label="登录方式"
        @keydown="onTabKeydown"
      >
        <button
          id="tab-pair"
          ref="pairTabEl"
          class="tab-btn"
          type="button"
          role="tab"
          aria-controls="panel-pair"
          :aria-selected="mode === 'pair'"
          :tabindex="mode === 'pair' ? 0 : -1"
          @click="selectMode('pair')"
        >
          <Smartphone class="h-4 w-4 shrink-0" aria-hidden="true" />
          <span>配对码登录</span>
        </button>
        <button
          id="tab-token"
          ref="tokenTabEl"
          class="tab-btn"
          type="button"
          role="tab"
          aria-controls="panel-token"
          :aria-selected="mode === 'token'"
          :tabindex="mode === 'token' ? 0 : -1"
          @click="selectMode('token')"
        >
          <KeyRound class="h-4 w-4 shrink-0" aria-hidden="true" />
          <span>访问令牌</span>
        </button>
      </div>

      <div
        id="panel-pair"
        role="tabpanel"
        aria-labelledby="tab-pair"
        :hidden="mode !== 'pair'"
      >
        <form class="space-y-3" novalidate @submit.prevent="submitPair">
          <div>
            <label class="block text-[12px] font-medium dim" for="pair-code">6 位配对码</label>
            <p id="pair-code-hint" class="mt-0.5 text-[11px] muted">
              在已登录设备的「管理后台 → 设置 → 设备与配对」生成一次性配对码
            </p>
            <input
              id="pair-code"
              :value="pairCode"
              class="field mt-2 min-h-[48px] text-center font-mono text-2xl font-semibold tracking-[0.35em] tabular-nums"
              type="text"
              inputmode="numeric"
              autocomplete="one-time-code"
              maxlength="6"
              pattern="\d{6}"
              aria-describedby="pair-code-hint"
              placeholder="000000"
              @input="onPairCodeInput"
            />
          </div>

          <div>
            <label class="block text-[12px] muted" for="device-name">设备名称（可选）</label>
            <input
              id="device-name"
              v-model="deviceName"
              class="field mt-1 min-h-[44px]"
              type="text"
              maxlength="48"
              placeholder="例如：我的手机 / 笔记本"
            />
          </div>

          <p v-if="err" role="alert" class="text-[12px]" style="color: var(--danger)">
            {{ err }}
          </p>

          <button class="btn btn-primary min-h-[44px] w-full" :disabled="busy" type="submit">
            {{ busy ? '配对中…' : '配对并进入' }}
          </button>
        </form>
      </div>

      <div
        id="panel-token"
        role="tabpanel"
        aria-labelledby="tab-token"
        :hidden="mode !== 'token'"
      >
        <form class="space-y-3" @submit.prevent="submitToken">
          <div>
            <label class="block text-[12px] muted" for="token">访问令牌</label>
            <input
              id="token"
              v-model="token"
              class="field mt-1 min-h-[44px] font-mono"
              type="password"
              autocomplete="current-password"
              placeholder="粘贴服务器面板令牌"
            />
          </div>

          <p v-if="err" role="alert" class="text-[12px]" style="color: var(--danger)">
            {{ err }}
          </p>

          <button class="btn btn-primary min-h-[44px] w-full" :disabled="busy" type="submit">
            {{ busy ? '验证中…' : '进入' }}
          </button>
        </form>

        <p
          v-if="!tauriDesktop"
          class="mt-3 rounded-xl border border-[var(--line)] bg-[var(--field-bg)] px-3 py-2 text-[11.5px] leading-5 dim"
        >
          手机或网页端建议优先使用「配对码登录」（默认仅面板查看，不含采集权限）；主令牌拥有全部管理与采集权限，建议仅在受信任的 Windows 桌面端使用。
        </p>

        <p class="mt-4 text-[11px] leading-5 muted">
          令牌位于服务器 <code class="font-mono">/etc/flashhub/config.toml</code> 的
          <code class="font-mono">server.token</code>。
        </p>
      </div>

      <div v-if="tauriDesktop" class="mt-5 border-t border-[var(--line)] pt-3 text-center">
        <button
          type="button"
          class="inline-flex min-h-[36px] items-center gap-1.5 text-[12px] muted hover:text-[var(--fg)]"
          @click="openServerSetup"
        >
          <Server class="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
          <span>切换服务器</span>
        </button>
      </div>
    </div>
  </div>
</template>
