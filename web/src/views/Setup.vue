<script setup lang="ts">
import { onMounted, ref } from 'vue'
import { useRouter } from 'vue-router'
import { ArrowRight, CheckCircle2, PlugZap, Server, XCircle } from 'lucide-vue-next'
import ThemeIcon from '../components/ThemeIcon.vue'
import {
  formatDesktopError,
  getAppVersion,
  getDesktopConfig,
  isTauriEnv,
  saveServerUrl,
  testServerUrl,
  type ServerTestResult,
} from '../desktop'
import { cycleTheme, themeLabel } from '../theme'

const router = useRouter()
const tauriDesktop = isTauriEnv()

const serverUrl = ref('')
const appVersion = ref('')
const testing = ref(false)
const saving = ref(false)
const testResult = ref<ServerTestResult | null>(null)
const err = ref('')
const probeFailed = ref(false)
const urlInputEl = ref<HTMLInputElement | null>(null)

function validateServerUrl(raw: string): string | null {
  const trimmed = raw.trim()
  if (!trimmed) return '请先输入 FlashHub 服务器地址'
  try {
    const candidate = /^[a-zA-Z][a-zA-Z\d+\-.]*:\/\//.test(trimmed) ? trimmed : `http://${trimmed}`
    const parsed = new URL(candidate)
    if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') {
      return '服务器地址仅支持 HTTP 或 HTTPS 协议'
    }
    if (!parsed.hostname) {
      return '服务器地址格式无效，请检查域名或 IP'
    }
    return null
  } catch {
    return '服务器地址格式无效，请输入有效的 HTTP / HTTPS 地址'
  }
}

function onUrlInput() {
  err.value = ''
  probeFailed.value = false
}

onMounted(async () => {
  if (!tauriDesktop) return
  const [cfgRes, verRes] = await Promise.allSettled([getDesktopConfig(), getAppVersion()])
  if (cfgRes.status === 'fulfilled' && cfgRes.value) {
    serverUrl.value = cfgRes.value.server ?? ''
  } else if (cfgRes.status === 'rejected') {
    err.value = formatDesktopError(cfgRes.reason, '读取已保存的服务器配置失败')
  }
  if (verRes.status === 'fulfilled' && verRes.value) {
    appVersion.value = verRes.value
  } else if (verRes.status === 'rejected' && !err.value) {
    err.value = formatDesktopError(verRes.reason, '读取客户端版本信息失败')
  }
})

async function onTest() {
  const raw = serverUrl.value.trim()
  const validationErr = validateServerUrl(raw)
  if (validationErr) {
    err.value = validationErr
    testResult.value = null
    probeFailed.value = false
    urlInputEl.value?.focus()
    return
  }
  testing.value = true
  err.value = ''
  probeFailed.value = false
  testResult.value = null
  try {
    const res = await testServerUrl(raw)
    testResult.value = res
    if (res.ok && res.normalized_url) {
      serverUrl.value = res.normalized_url
    } else if (!res.ok) {
      err.value = res.error || '无法连接到该服务器，请检查地址与网络'
      probeFailed.value = true
    }
  } catch (e: unknown) {
    err.value = formatDesktopError(e, '连接测试失败')
    probeFailed.value = true
  } finally {
    testing.value = false
  }
}

async function onSaveAndConnect() {
  const raw = serverUrl.value.trim()
  const validationErr = validateServerUrl(raw)
  if (validationErr) {
    err.value = validationErr
    probeFailed.value = false
    urlInputEl.value?.focus()
    return
  }
  saving.value = true
  err.value = ''
  probeFailed.value = false
  try {
    // 若尚未测试通过，先测一次以给出清晰反馈
    if (!testResult.value?.ok || testResult.value.normalized_url !== raw) {
      const check = await testServerUrl(raw)
      testResult.value = check
      if (!check.ok) {
        err.value = check.error || '服务器连通性校验未通过，请确认地址正确'
        probeFailed.value = true
        saving.value = false
        return
      }
      if (check.normalized_url) serverUrl.value = check.normalized_url
    }
    await saveServerUrl(serverUrl.value.trim())
  } catch (e: unknown) {
    err.value = formatDesktopError(e, '保存服务器地址失败')
    probeFailed.value = true
  } finally {
    saving.value = false
  }
}

async function onForceConnect() {
  const raw = serverUrl.value.trim()
  const validationErr = validateServerUrl(raw)
  if (validationErr) {
    err.value = validationErr
    urlInputEl.value?.focus()
    return
  }
  saving.value = true
  err.value = ''
  try {
    await saveServerUrl(raw)
  } catch (e: unknown) {
    err.value = formatDesktopError(e, '保存服务器地址失败')
    probeFailed.value = true
  } finally {
    saving.value = false
  }
}
</script>

<template>
  <div class="relative z-10 grid min-h-[calc(100dvh-var(--titlebar-h,0px))] place-items-center p-6">
    <button
      class="glass glass-clear glass-hover theme-fab"
      type="button"
      :aria-label="`外观：${themeLabel}`"
      @click="cycleTheme"
    >
      <ThemeIcon />
      <span class="sr-only">外观：{{ themeLabel }}</span>
    </button>

    <div class="glass w-full max-w-md space-y-5 p-6">
      <div class="flex items-center gap-3">
        <img src="/icon-192.png?v=4" alt="" class="h-11 w-11 shrink-0 rounded-2xl" />
        <div class="min-w-0 flex-1">
          <div class="flex items-center gap-2">
            <h1 class="text-lg font-semibold tracking-tight">连接 FlashHub 服务器</h1>
            <span v-if="appVersion" class="badge">v{{ appVersion }}</span>
          </div>
          <p class="text-[12px] muted">桌面客户端首次引导与服务器切换</p>
        </div>
      </div>

      <template v-if="!tauriDesktop">
        <div class="rounded-xl border border-[var(--line)] bg-[var(--field-bg)] p-4 text-[13px] leading-6">
          <p class="font-medium">此页面用于桌面端配置服务器</p>
          <p class="mt-1 text-[12px] muted">
            当前正在浏览器中访问网页版，无需手动配置服务器地址，直接登录即可使用。
          </p>
        </div>
        <button
          type="button"
          class="btn btn-primary min-h-[44px] w-full"
          @click="router.push('/login')"
        >
          返回登录
        </button>
      </template>

      <template v-else>
        <ol class="grid grid-cols-3 gap-2 text-center text-[11px] muted">
          <li class="rounded-lg border border-[var(--line)] bg-[var(--field-bg)] px-2 py-2">
            <div class="font-semibold dim">1. 填写地址</div>
            <div class="mt-0.5">HTTP / HTTPS</div>
          </li>
          <li class="rounded-lg border border-[var(--line)] bg-[var(--field-bg)] px-2 py-2">
            <div class="font-semibold dim">2. 测试连接</div>
            <div class="mt-0.5">校验服务状态</div>
          </li>
          <li class="rounded-lg border border-[var(--line)] bg-[var(--field-bg)] px-2 py-2">
            <div class="font-semibold dim">3. 进入登录</div>
            <div class="mt-0.5">配对码或令牌</div>
          </li>
        </ol>

        <form class="space-y-4" novalidate @submit.prevent="onSaveAndConnect">
          <div>
            <label class="block text-[12px] font-medium dim" for="server-url">
              FlashHub 服务器地址
            </label>
            <p id="server-url-hint" class="mt-0.5 text-[11px] muted">
              填写部署好的服务端地址（支持域名或局域网 IP + 端口）
            </p>
            <div class="relative mt-2">
              <Server
                class="pointer-events-none absolute top-1/2 left-3 h-4 w-4 -translate-y-1/2 muted"
                aria-hidden="true"
              />
              <input
                id="server-url"
                ref="urlInputEl"
                v-model="serverUrl"
                type="url"
                class="field field-with-icon min-h-[44px] pl-10 font-mono text-[13px]"
                placeholder="https://hub.example.com:8443"
                autocorrect="off"
                autocapitalize="none"
                spellcheck="false"
                enterkeyhint="done"
                :aria-invalid="err ? 'true' : 'false'"
                :aria-describedby="err ? 'server-url-hint server-url-error' : 'server-url-hint'"
                @input="onUrlInput"
              />
            </div>
          </div>

          <!-- 校验成功反馈 -->
          <div
            v-if="testResult?.ok"
            role="status"
            aria-live="polite"
            class="rounded-xl border px-3.5 py-3 text-[12.5px]"
            style="border-color: var(--ok-line); background: var(--ok-bg)"
          >
            <div class="flex items-center gap-2 font-medium" style="color: var(--ok)">
              <CheckCircle2 class="h-4 w-4 shrink-0" aria-hidden="true" />
              <span>连接成功</span>
            </div>
            <div class="mt-1.5 flex flex-wrap gap-2 text-[11.5px] dim">
              <span v-if="testResult.version" class="badge badge-ok">
                服务端 v{{ testResult.version }}
              </span>
              <span class="badge" :class="testResult.llm_enabled ? 'badge-ok' : 'badge-warn'">
                {{ testResult.llm_enabled ? 'LLM 已启用' : 'LLM 未配置' }}
              </span>
              <span
                v-if="typeof testResult.owner_configured === 'boolean'"
                class="badge"
              >
                {{ testResult.owner_configured ? '已配置管理员 QQ' : '未配置管理员 QQ' }}
              </span>
            </div>
          </div>

          <!-- 校验或保存错误 -->
          <div
            v-if="err"
            id="server-url-error"
            role="alert"
            class="space-y-2.5 rounded-xl border px-3.5 py-3 text-[12.5px]"
            style="color: var(--danger); border-color: var(--danger-line); background: var(--danger-bg)"
          >
            <div class="flex items-start gap-2">
              <XCircle class="mt-0.5 h-4 w-4 shrink-0" aria-hidden="true" />
              <span class="break-words">{{ err }}</span>
            </div>
            <div v-if="probeFailed" class="pt-0.5">
              <button
                type="button"
                class="btn min-h-[44px] w-full justify-center text-[12.5px]"
                :disabled="saving || testing"
                @click="onForceConnect"
              >
                <span>{{ saving ? '正在打开…' : '忽略探测，直接打开该地址' }}</span>
                <ArrowRight class="h-4 w-4 shrink-0" aria-hidden="true" />
              </button>
            </div>
          </div>

          <div class="flex flex-col gap-2 sm:flex-row">
            <button
              type="button"
              class="btn min-h-[44px] flex-1"
              :disabled="testing || saving"
              @click="onTest"
            >
              <PlugZap class="h-4 w-4 shrink-0" aria-hidden="true" />
              <span>{{ testing ? '测试中…' : '测试连接' }}</span>
            </button>
            <button
              type="submit"
              class="btn btn-primary min-h-[44px] flex-1"
              :disabled="saving || testing"
            >
              {{ saving ? '正在连接…' : '连接并进入登录' }}
            </button>
          </div>
        </form>
      </template>
    </div>
  </div>
</template>
