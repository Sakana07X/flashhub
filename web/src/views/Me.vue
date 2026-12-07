<script setup lang="ts">
import { computed, onMounted, ref, type Component } from 'vue'
import { RouterLink, useRouter } from 'vue-router'
import {
  ArrowRight,
  Download,
  ExternalLink,
  LogOut,
  Monitor,
  Moon,
  RefreshCw,
  Server,
  ShieldCheck,
  Sun,
  Wifi,
  WifiOff,
} from 'lucide-vue-next'
import { setToken } from '../api'
import {
  checkUpdate,
  getAppVersion,
  getDesktopConfig,
  hasTauriEventApi,
  installUpdate,
  isTauriEnv,
  openExternalUrl,
  openServerSetup,
  type UpdateCheckResult,
} from '../desktop'
import { clearOfflineCache, isLocalOfflineOrigin, offlineState } from '../offline'
import { setTheme, themeState as theme, type Theme } from '../theme'

const router = useRouter()
const tauriDesktop = isTauriEnv()
const localOffline = isLocalOfflineOrigin()

const appearances: { value: Theme; label: string; icon: Component }[] = [
  { value: 'system', label: '跟随系统', icon: Monitor },
  { value: 'light', label: '浅色', icon: Sun },
  { value: 'dark', label: '深色', icon: Moon },
]

const serverUrl = ref('')
const appVersion = ref('')

// 更新状态
const checkingUpdate = ref(false)
const installingUpdate = ref(false)
const updateInfo = ref<UpdateCheckResult | null>(null)
const updateErr = ref('')
const updateProgress = ref<number | null>(null)
const hasEventApi = hasTauriEventApi()

const displayServer = computed(() => {
  if (serverUrl.value) return serverUrl.value
  if (offlineState.serverUrl) return offlineState.serverUrl
  if (typeof window !== 'undefined' && !localOffline) return window.location.origin
  return '未配置'
})

onMounted(async () => {
  if (!tauriDesktop) return
  const [cfg, ver] = await Promise.allSettled([getDesktopConfig(), getAppVersion()])
  if (cfg.status === 'fulfilled' && cfg.value) {
    if (cfg.value.server) serverUrl.value = cfg.value.server
    if (cfg.value.version) appVersion.value = cfg.value.version
  }
  if (ver.status === 'fulfilled' && ver.value) {
    appVersion.value = ver.value
  }
})

async function onSwitchServer() {
  if (tauriDesktop) {
    await openServerSetup()
  } else {
    void router.push('/setup')
  }
}

async function onCheckUpdate() {
  if (!tauriDesktop || checkingUpdate.value) return
  checkingUpdate.value = true
  updateErr.value = ''
  updateProgress.value = null
  try {
    const res = await checkUpdate()
    updateInfo.value = res
    if (res?.current_version) appVersion.value = res.current_version
    if (res?.error) {
      updateErr.value = res.error
    }
  } catch (e: any) {
    updateErr.value = e?.message || '检查更新失败，请稍后重试'
  } finally {
    checkingUpdate.value = false
  }
}

async function onInstallUpdate() {
  if (!tauriDesktop || installingUpdate.value) return
  installingUpdate.value = true
  updateErr.value = ''
  updateProgress.value = hasEventApi ? 0 : null
  try {
    await installUpdate((payload) => {
      if (typeof payload.percent === 'number' && Number.isFinite(payload.percent)) {
        updateProgress.value = Math.min(100, Math.max(0, Math.round(payload.percent)))
      } else if (
        typeof payload.downloaded === 'number' &&
        typeof payload.total === 'number' &&
        payload.total > 0
      ) {
        updateProgress.value = Math.min(
          100,
          Math.max(0, Math.round((payload.downloaded / payload.total) * 100)),
        )
      }
    })
  } catch (e: any) {
    updateErr.value = e?.message || '自动更新失败，请尝试前往 Release 页面手动下载安装'
  } finally {
    installingUpdate.value = false
  }
}

async function onOpenRelease() {
  const url = updateInfo.value?.release_url
  if (!url) return
  await openExternalUrl(url)
}

function logout() {
  setToken('')
  void clearOfflineCache()
  router.push('/login')
}
</script>

<template>
  <div class="mx-auto max-w-2xl space-y-4 stagger">
    <header>
      <h1 class="text-xl font-semibold tracking-tight">我的</h1>
      <p class="text-[12px] muted">外观偏好、连接状态与客户端管理</p>
    </header>

    <!-- 外观三态切换 -->
    <section class="glass px-4 py-4">
      <h2 class="text-[13px] font-medium">外观主题</h2>
      <div class="mt-3 grid grid-cols-3 gap-2">
        <button
          v-for="o in appearances"
          :key="o.value"
          type="button"
          class="btn min-h-[44px] justify-center gap-2"
          :class="{ 'btn-primary': theme === o.value }"
          :aria-pressed="theme === o.value"
          @click="setTheme(o.value)"
        >
          <component :is="o.icon" class="h-4 w-4 shrink-0" aria-hidden="true" />
          <span>{{ o.label }}</span>
        </button>
      </div>
    </section>

    <!-- 连接状态与服务器 -->
    <section class="glass space-y-3 px-4 py-4">
      <div class="flex flex-wrap items-center justify-between gap-2">
        <div class="flex items-center gap-2">
          <WifiOff
            v-if="offlineState.active"
            class="h-4 w-4 shrink-0"
            style="color: var(--warn)"
            aria-hidden="true"
          />
          <Wifi
            v-else
            class="h-4 w-4 shrink-0"
            style="color: var(--ok)"
            aria-hidden="true"
          />
          <h2 class="text-[13px] font-medium">连接状态</h2>
        </div>
        <span :class="offlineState.active ? 'badge badge-warn' : 'badge badge-ok'">
          {{ offlineState.active ? '离线模式' : '已连接' }}
        </span>
      </div>

      <div class="rounded-xl border border-[var(--line)] bg-[var(--field-bg)] px-3.5 py-2.5">
        <div class="text-[11px] muted">当前服务器</div>
        <div class="mt-0.5 truncate font-mono text-[13px]">{{ displayServer }}</div>
      </div>

      <div v-if="tauriDesktop" class="flex justify-end">
        <button type="button" class="btn min-h-[44px]" @click="onSwitchServer">
          <Server class="h-4 w-4 shrink-0" aria-hidden="true" />
          <span>切换服务器</span>
        </button>
      </div>
    </section>

    <!-- 桌面客户端更新卡片（仅 Tauri 桌面端显示） -->
    <section v-if="tauriDesktop" class="glass space-y-3 px-4 py-4">
      <div class="flex flex-wrap items-center justify-between gap-2">
        <div>
          <h2 class="text-[13px] font-medium">桌面客户端更新</h2>
          <p class="mt-0.5 text-[12px] muted">
            当前版本：{{ appVersion ? `v${appVersion}` : '读取中…' }}
          </p>
        </div>
        <button
          type="button"
          class="btn min-h-[44px] shrink-0"
          :disabled="checkingUpdate || installingUpdate"
          @click="onCheckUpdate"
        >
          <RefreshCw
            class="h-4 w-4 shrink-0"
            :class="{ 'animate-spin': checkingUpdate }"
            aria-hidden="true"
          />
          <span>{{ checkingUpdate ? '检查中…' : '检查更新' }}</span>
        </button>
      </div>

      <div
        v-if="updateInfo && !updateInfo.available && !updateErr"
        role="status"
        aria-live="polite"
        class="rounded-xl border border-[var(--line)] bg-[var(--field-bg)] px-3.5 py-2.5 text-[12.5px] dim"
      >
        当前已是最新版本（v{{ updateInfo.current_version || appVersion }}）。
      </div>

      <div
        v-if="updateInfo?.available"
        role="status"
        aria-live="polite"
        class="space-y-3 rounded-xl border p-3.5"
        style="border-color: var(--ok-line); background: var(--ok-bg)"
      >
        <div class="flex flex-wrap items-center justify-between gap-2">
          <div class="flex items-center gap-2">
            <span class="badge badge-ok">发现新版本</span>
            <span class="font-mono text-sm font-semibold">v{{ updateInfo.version }}</span>
          </div>
          <span v-if="updateInfo.pub_date" class="text-[11px] muted">{{ updateInfo.pub_date }}</span>
        </div>

        <p
          v-if="updateInfo.notes"
          class="max-h-40 overflow-auto rounded-lg border border-[var(--line)] bg-[var(--field-bg)] p-2.5 text-[12px] leading-5 whitespace-pre-wrap dim"
        >
          {{ updateInfo.notes }}
        </p>

        <div v-if="installingUpdate" class="space-y-1.5">
          <div class="flex items-center justify-between text-[11.5px] dim">
            <span>正在下载并验证安装包…</span>
            <span v-if="updateProgress !== null" class="font-mono tabular-nums">
              {{ updateProgress }}%
            </span>
          </div>
          <div
            class="progress-track"
            role="progressbar"
            :aria-valuenow="updateProgress ?? undefined"
            aria-valuemin="0"
            aria-valuemax="100"
          >
            <div
              class="progress-fill"
              :class="{ 'progress-indeterminate': updateProgress === null }"
              :style="updateProgress !== null ? { width: `${updateProgress}%` } : undefined"
            />
          </div>
        </div>

        <div class="flex flex-wrap gap-2">
          <button
            type="button"
            class="btn btn-primary min-h-[44px]"
            :disabled="installingUpdate"
            @click="onInstallUpdate"
          >
            <Download class="h-4 w-4 shrink-0" aria-hidden="true" />
            <span>{{ installingUpdate ? '更新中…' : '立即更新并重启' }}</span>
          </button>
          <button
            v-if="updateInfo.release_url"
            type="button"
            class="btn min-h-[44px]"
            @click="onOpenRelease"
          >
            <ExternalLink class="h-4 w-4 shrink-0" aria-hidden="true" />
            <span>手动下载</span>
          </button>
        </div>
      </div>

      <div
        v-if="updateErr"
        role="alert"
        class="space-y-2 rounded-xl border px-3.5 py-3 text-[12.5px]"
        style="color: var(--danger); border-color: var(--danger-line); background: var(--danger-bg)"
      >
        <p>{{ updateErr }}</p>
        <button
          v-if="updateInfo?.release_url"
          type="button"
          class="btn min-h-[40px]"
          @click="onOpenRelease"
        >
          <ExternalLink class="h-4 w-4 shrink-0" aria-hidden="true" />
          <span>打开 Release 页面手动下载</span>
        </button>
      </div>
    </section>

    <!-- 服务端管理入口 -->
    <section class="glass px-4 py-4">
      <div class="flex flex-wrap items-center justify-between gap-3">
        <div class="min-w-0">
          <div class="flex items-center gap-2">
            <ShieldCheck class="h-4 w-4 shrink-0" style="color: var(--accent)" aria-hidden="true" />
            <h2 class="text-[13px] font-medium">服务端管理后台</h2>
          </div>
          <p class="mt-1 text-[12px] muted">
            查看处理管道与采集端心跳、审批群来源、编辑过滤规则、角色卡与系统设置。
          </p>
        </div>
        <RouterLink
          to="/admin/overview"
          class="btn btn-primary min-h-[44px] shrink-0"
        >
          <span>进入管理后台</span>
          <ArrowRight class="h-4 w-4 shrink-0" aria-hidden="true" />
        </RouterLink>
      </div>
    </section>

    <!-- 退出登录（本地离线源下隐藏） -->
    <section v-if="!localOffline" class="glass px-4 py-3.5">
      <button
        type="button"
        class="btn btn-danger min-h-[44px] w-full"
        @click="logout"
      >
        <LogOut class="h-4 w-4 shrink-0" aria-hidden="true" />
        <span>退出登录</span>
      </button>
    </section>
  </div>
</template>
