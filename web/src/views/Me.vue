<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, type Component } from 'vue'
import { RouterLink, useRouter } from 'vue-router'
import {
  ArrowRight,
  Bell,
  Check,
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
import { api, fmtTime, setToken, type ServerUpdateStatus, type UpdateMode } from '../api'
import {
  checkUpdate,
  formatDesktopError,
  getAppVersion,
  getDesktopConfig,
  getUpdateStatus,
  hasTauriEventApi,
  installUpdate,
  isTauriEnv,
  listenDesktopUpdateAvailable,
  openExternalUrl,
  openServerSetup,
  saveNotificationConfig,
  saveUpdateConfig,
  type DesktopUpdateStatus,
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
const desktopNotificationsEnabled = ref(true)
const savingNotifications = ref(false)
const notificationMsg = ref('')
const notificationErr = ref('')

// 更新状态与策略
const UPDATE_INTERVAL_OPTIONS = [
  { value: 6, label: '每 6 小时' },
  { value: 12, label: '每 12 小时' },
  { value: 24, label: '每天（24 小时）' },
  { value: 72, label: '每 3 天（72 小时）' },
  { value: 168, label: '每周（168 小时）' },
]

const checkingUpdate = ref(false)
const installingUpdate = ref(false)
const savingPolicy = ref(false)
const updateInfo = ref<DesktopUpdateStatus | null>(null)
const policyMode = ref<UpdateMode>('manual')
const policyIntervalHours = ref<number>(24)
const policyMsg = ref('')
const updateErr = ref('')
const updateProgress = ref<number | null>(null)
const hasEventApi = hasTauriEventApi()
const serverUpdate = ref<ServerUpdateStatus | null>(null)
let disposed = false
let unlistenUpdate: (() => void) | null = null

const intervalOptions = computed(() => {
  const current = policyIntervalHours.value
  if (
    Number.isFinite(current) &&
    current > 0 &&
    !UPDATE_INTERVAL_OPTIONS.some((o) => o.value === current)
  ) {
    return [...UPDATE_INTERVAL_OPTIONS, { value: current, label: `每 ${current} 小时` }]
  }
  return UPDATE_INTERVAL_OPTIONS
})

const desktopStateLabel = computed(() => {
  const s = updateInfo.value?.state
  switch (s) {
    case 'checking':
      return '正在检查更新'
    case 'downloading':
      return '正在下载安装包'
    case 'installing':
      return '正在安装更新'
    case 'failed':
      return '上次检查或安装失败'
    default:
      return '空闲'
  }
})

function syncDesktopStatus(st: DesktopUpdateStatus | null) {
  if (!st) return
  updateInfo.value = st
  if (st.current_version) appVersion.value = st.current_version
  policyMode.value = st.mode === 'auto' ? 'auto' : 'manual'
  if (typeof st.interval_hours === 'number' && st.interval_hours > 0) {
    policyIntervalHours.value = st.interval_hours
  }
  updateErr.value = st.error || ''
}

const displayServer = computed(() => {
  if (serverUrl.value) return serverUrl.value
  if (offlineState.serverUrl) return offlineState.serverUrl
  if (typeof window !== 'undefined' && !localOffline) return window.location.origin
  return '未配置'
})

onMounted(async () => {
  if (!offlineState.active && !localOffline) {
    api
      .serverUpdateStatus()
      .then((res) => {
        serverUpdate.value = res
      })
      .catch(() => {
        /* 静默忽略 */
      })
  }
  if (!tauriDesktop) return
  const [cfg, ver, st] = await Promise.allSettled([
    getDesktopConfig(),
    getAppVersion(),
    getUpdateStatus(),
  ])
  if (cfg.status === 'fulfilled' && cfg.value) {
    if (cfg.value.server) serverUrl.value = cfg.value.server
    desktopNotificationsEnabled.value = cfg.value.notifications?.enabled ?? true
    if (cfg.value.update) {
      policyMode.value = cfg.value.update.mode === 'auto' ? 'auto' : 'manual'
      if (cfg.value.update.interval_hours > 0) {
        policyIntervalHours.value = cfg.value.update.interval_hours
      }
    }
  }
  if (ver.status === 'fulfilled' && ver.value) {
    appVersion.value = ver.value
  }
  if (st.status === 'fulfilled' && st.value && !disposed) {
    syncDesktopStatus(st.value)
  } else if (st.status === 'rejected' && !disposed) {
    updateErr.value = formatDesktopError(st.reason, '读取桌面客户端更新状态失败')
  }
  if (!disposed && !updateErr.value) {
    if (cfg.status === 'rejected') {
      updateErr.value = formatDesktopError(cfg.reason, '读取桌面客户端配置失败')
    } else if (ver.status === 'rejected') {
      updateErr.value = formatDesktopError(ver.reason, '读取桌面客户端版本失败')
    }
  }
  if (disposed) return
  const unlisten = await listenDesktopUpdateAvailable((status) => {
    if (!disposed) syncDesktopStatus(status)
  })
  if (disposed) {
    try {
      unlisten?.()
    } catch {
      /* ignore */
    }
  } else {
    unlistenUpdate = unlisten
  }
})

onUnmounted(() => {
  disposed = true
  if (unlistenUpdate) {
    try {
      unlistenUpdate()
    } catch {
      /* ignore */
    }
    unlistenUpdate = null
  }
})

async function onToggleDesktopNotifications(e: Event) {
  if (!tauriDesktop || savingNotifications.value) return
  const nextEnabled = (e.target as HTMLInputElement).checked
  const prevEnabled = desktopNotificationsEnabled.value
  desktopNotificationsEnabled.value = nextEnabled
  savingNotifications.value = true
  notificationErr.value = ''
  notificationMsg.value = ''
  try {
    const cfg = await saveNotificationConfig(nextEnabled)
    if (cfg) {
      desktopNotificationsEnabled.value = cfg.notifications?.enabled ?? nextEnabled
    }
    notificationMsg.value = desktopNotificationsEnabled.value
      ? '已开启重要消息桌面弹窗通知'
      : '已关闭重要消息桌面弹窗通知'
  } catch (err: unknown) {
    desktopNotificationsEnabled.value = prevEnabled
    notificationErr.value = formatDesktopError(err, '保存桌面通知设置失败')
  } finally {
    savingNotifications.value = false
  }
}

async function onSavePolicy() {
  if (!tauriDesktop || savingPolicy.value) return
  savingPolicy.value = true
  updateErr.value = ''
  policyMsg.value = ''
  try {
    const res = await saveUpdateConfig({
      mode: policyMode.value,
      interval_hours: Number(policyIntervalHours.value) || 24,
    })
    syncDesktopStatus(res)
    policyMsg.value = '更新策略已保存'
  } catch (e: unknown) {
    updateErr.value = formatDesktopError(e, '保存更新策略失败')
  } finally {
    savingPolicy.value = false
  }
}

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
  policyMsg.value = ''
  updateProgress.value = null
  try {
    const res = await checkUpdate()
    syncDesktopStatus(res)
  } catch (e: unknown) {
    updateErr.value = formatDesktopError(e, '检查更新失败，请稍后重试')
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
  } catch (e: unknown) {
    updateErr.value = formatDesktopError(e, '自动更新失败，请尝试前往 Release 页面手动下载安装')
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
  void setToken('')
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

    <!-- 桌面端系统通知开关（仅 Tauri 桌面端显示） -->
    <section v-if="tauriDesktop" class="glass space-y-3 px-4 py-4">
      <div class="flex items-center gap-2">
        <Bell class="h-4 w-4 shrink-0" style="color: var(--accent)" aria-hidden="true" />
        <h2 class="text-[13px] font-medium">桌面系统通知</h2>
      </div>

      <label
        class="switch-row"
        :class="{ 'switch-row-disabled': savingNotifications }"
      >
        <span class="min-w-0">
          <span class="block text-[13px] font-medium">重要消息系统通知（Windows 桌面弹窗）</span>
          <span class="block text-[11.5px] muted">
            窗口处于后台或未聚焦时，通过系统通知提醒新到达的重要消息
          </span>
        </span>
        <input
          type="checkbox"
          role="switch"
          :checked="desktopNotificationsEnabled"
          :aria-checked="desktopNotificationsEnabled ? 'true' : 'false'"
          :disabled="savingNotifications"
          class="fh-switch mt-0.5"
          @change="onToggleDesktopNotifications"
        />
      </label>

      <p
        v-if="notificationMsg"
        role="status"
        aria-live="polite"
        class="text-[12px]"
        style="color: var(--ok)"
      >
        {{ notificationMsg }}
      </p>
      <p
        v-if="notificationErr"
        role="alert"
        class="rounded-xl border px-3.5 py-2.5 text-[12.5px]"
        style="color: var(--danger); border-color: var(--danger-line); background: var(--danger-bg)"
      >
        {{ notificationErr }}
      </p>
    </section>

    <!-- 桌面客户端更新卡片（仅 Tauri 桌面端显示） -->
    <section v-if="tauriDesktop" class="glass space-y-4 px-4 py-4">
      <div class="flex flex-wrap items-start justify-between gap-2">
        <div class="min-w-0 space-y-1">
          <div class="flex flex-wrap items-center gap-2">
            <h2 class="text-[13px] font-medium">桌面客户端更新</h2>
            <span v-if="appVersion" class="badge font-mono">v{{ appVersion }}</span>
            <span v-if="updateInfo?.available && updateInfo?.version" class="badge badge-ok font-mono">
              有新版本 v{{ updateInfo.version }}
            </span>
          </div>
          <div class="flex flex-wrap gap-x-3 gap-y-0.5 text-[11.5px] muted">
            <span>状态：{{ desktopStateLabel }}</span>
            <span>
              上次检查：{{ updateInfo?.last_checked_at ? fmtTime(updateInfo.last_checked_at) : '尚未检查' }}
            </span>
          </div>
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
          <span>{{ checkingUpdate ? '检查中…' : '立即检查' }}</span>
        </button>
      </div>

      <!-- 更新方式与检查周期 -->
      <div class="space-y-3 rounded-xl border border-[var(--line)] bg-[var(--field-bg)] p-3.5">
        <fieldset class="space-y-2">
          <legend class="text-[12px] font-medium dim">更新方式</legend>
          <div class="grid gap-2 sm:grid-cols-2">
            <label class="policy-option">
              <input
                v-model="policyMode"
                type="radio"
                name="desktop-update-mode"
                value="manual"
                class="sr-only"
                @change="policyMsg = ''"
              />
              <span class="flex items-center justify-between gap-2 text-[13px] font-medium">
                <span>手动更新</span>
                <Check
                  v-if="policyMode === 'manual'"
                  class="h-4 w-4 shrink-0"
                  style="color: var(--accent)"
                  aria-hidden="true"
                />
              </span>
              <span class="text-[11.5px] leading-4 muted">
                仅在发现新版本时给出提示，由你决定何时安装
              </span>
            </label>
            <label class="policy-option">
              <input
                v-model="policyMode"
                type="radio"
                name="desktop-update-mode"
                value="auto"
                class="sr-only"
                @change="policyMsg = ''"
              />
              <span class="flex items-center justify-between gap-2 text-[13px] font-medium">
                <span>自动更新</span>
                <Check
                  v-if="policyMode === 'auto'"
                  class="h-4 w-4 shrink-0"
                  style="color: var(--accent)"
                  aria-hidden="true"
                />
              </span>
              <span class="text-[11.5px] leading-4 muted">
                按设定周期自动检查、验签下载并重启更新
              </span>
            </label>
          </div>
        </fieldset>

        <div class="flex flex-col gap-2 sm:flex-row sm:items-end">
          <label class="block flex-1">
            <span class="text-[12px] font-medium dim">检查 / 更新周期</span>
            <select
              v-model.number="policyIntervalHours"
              class="field mt-1 min-h-[44px]"
              @change="policyMsg = ''"
            >
              <option v-for="opt in intervalOptions" :key="opt.value" :value="opt.value">
                {{ opt.label }}
              </option>
            </select>
          </label>
          <button
            type="button"
            class="btn btn-primary min-h-[44px] shrink-0"
            :disabled="savingPolicy || installingUpdate"
            @click="onSavePolicy"
          >
            {{ savingPolicy ? '保存中…' : '保存更新策略' }}
          </button>
        </div>

        <p v-if="policyMsg" role="status" aria-live="polite" class="text-[12px]" style="color: var(--ok)">
          {{ policyMsg }}
        </p>
      </div>

      <div
        v-if="updateInfo && !updateInfo.available && !updateErr && updateInfo.last_checked_at"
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
          <div class="flex flex-wrap items-center gap-2">
            <ShieldCheck class="h-4 w-4 shrink-0" style="color: var(--accent)" aria-hidden="true" />
            <h2 class="text-[13px] font-medium">服务端管理后台</h2>
            <span
              v-if="serverUpdate?.available && serverUpdate?.latest_version"
              class="badge badge-ok font-mono"
            >
              新版本 v{{ serverUpdate.latest_version }}
            </span>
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
