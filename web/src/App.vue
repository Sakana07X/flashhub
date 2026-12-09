<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, watch } from 'vue'
import { RouterLink, RouterView, useRoute, useRouter } from 'vue-router'
import {
  ArrowLeft,
  ArrowRight,
  Download,
  LogOut,
  Menu,
  RefreshCw,
  Server,
  ShieldCheck,
  Sparkles,
  WifiOff,
  X,
} from 'lucide-vue-next'
import {
  SERVER_VERSION_EVENT,
  api,
  fmtTime,
  getToken,
  setToken,
  syncDesktopSessionWithServer,
  type ServerUpdateStatus,
} from './api'
import {
  DESKTOP_NOTIFICATION_CONFIG_EVENT,
  customTitlebarEnabled,
  getDesktopConfig,
  getUpdateStatus,
  isTauriEnv,
  listenDesktopUpdateAvailable,
  openServerSetup,
  sendDesktopNotification,
  type DesktopUpdateStatus,
} from './desktop'
import {
  appDockNav,
  findNavLabel,
  getNavForArea,
  installViewTransitions,
  type NavArea,
} from './nav'
import {
  clearOfflineCache,
  isLocalOfflineOrigin,
  offlineState,
  retryReconnect,
} from './offline'
import { cycleTheme, themeLabel, themeShortLabel } from './theme'
import DesktopTitlebar from './components/DesktopTitlebar.vue'
import ThemeIcon from './components/ThemeIcon.vue'

const route = useRoute()
const router = useRouter()

// 路由切走动 View Transitions；桌面才启用，移动端见 nav.ts 的守卫
installViewTransitions(router)

const bare = computed(() => route.meta.bare === true)
const area = computed<NavArea>(() => (route.meta.area === 'admin' ? 'admin' : 'app'))
const isAdmin = computed(() => area.value === 'admin')
const currentNav = computed(() => getNavForArea(area.value))
const localOffline = isLocalOfflineOrigin()
const tauriDesktop = isTauriEnv()

const DISMISS_DESKTOP_KEY = 'flashhub.dismissed_desktop_update'
const DISMISS_SERVER_KEY = 'flashhub.dismissed_server_update'
const DISMISS_UI_RELOAD_KEY = 'flashhub.dismissed_ui_reload_version'

function readSessionKey(key: string): string {
  try {
    return sessionStorage.getItem(key) || ''
  } catch {
    return ''
  }
}

function writeSessionKey(key: string, val: string) {
  try {
    sessionStorage.setItem(key, val)
  } catch {
    /* ignore */
  }
}

const desktopUpdate = ref<DesktopUpdateStatus | null>(null)
const serverUpdate = ref<ServerUpdateStatus | null>(null)
const dismissedDesktopVer = ref(readSessionKey(DISMISS_DESKTOP_KEY))
const dismissedServerVer = ref(readSessionKey(DISMISS_SERVER_KEY))
const uiReloadVersion = ref('')
const dismissedUiReloadVer = ref(readSessionKey(DISMISS_UI_RELOAD_KEY))
const reloadingUi = ref(false)
let loadedBundleVersion =
  typeof __WEB_BUILD_VERSION__ === 'string' ? __WEB_BUILD_VERSION__.trim() : ''
let desktopUpdateChecked = false
let serverUpdateChecked = false
let disposed = false
let unlistenDesktopUpdate: (() => void) | null = null

const UI_VERSION_CHECK_THROTTLE_MS = 15_000
const UI_VERSION_POLL_INTERVAL_MS = 60_000
const UI_VERSION_TIMEOUT_MS = 8_000
let uiVersionTimer: number | null = null
let uiVersionAbort: AbortController | null = null
let uiVersionCheckInFlight = false
let lastUiVersionCheckAt = 0
let reloadResetTimer: number | null = null

const IMPORTANT_POLL_INTERVAL_MS = 30_000
let importantPollTimer: number | null = null
let importantPollInFlight = false
let lastNotifiedImportantId: number | null = null
let desktopNotificationsEnabled = true
let notificationConfigLoaded = false

const showDesktopUpdateBanner = computed(() => {
  if (bare.value || !tauriDesktop || localOffline) return false
  const st = desktopUpdate.value
  if (!st || st.mode !== 'manual' || !st.available || !st.version) return false
  return dismissedDesktopVer.value !== st.version
})

const hasServerUpdate = computed(() => {
  if (bare.value || localOffline || offlineState.active) return false
  return Boolean(serverUpdate.value?.available && serverUpdate.value?.latest_version)
})

const showServerUpdateBanner = computed(() => {
  if (!hasServerUpdate.value || !isAdmin.value) return false
  const st = serverUpdate.value
  if (!st || st.mode !== 'manual' || !st.latest_version) return false
  return dismissedServerVer.value !== st.latest_version
})

const showUiReloadBanner = computed(() => {
  if (localOffline || !uiReloadVersion.value) return false
  return dismissedUiReloadVer.value !== uiReloadVersion.value
})

function dismissUiReload() {
  const ver = uiReloadVersion.value
  if (!ver) return
  dismissedUiReloadVer.value = ver
  writeSessionKey(DISMISS_UI_RELOAD_KEY, ver)
}

function reloadForNewUi() {
  if (reloadingUi.value) return
  reloadingUi.value = true
  if (reloadResetTimer !== null) {
    window.clearTimeout(reloadResetTimer)
  }
  reloadResetTimer = window.setTimeout(() => {
    reloadResetTimer = null
    if (!disposed) reloadingUi.value = false
  }, 3000)
  window.location.reload()
}

async function checkServerUiVersion(force = false) {
  if (disposed || localOffline || uiVersionCheckInFlight) return
  const now = Date.now()
  if (!force && now - lastUiVersionCheckAt < UI_VERSION_CHECK_THROTTLE_MS) return
  uiVersionCheckInFlight = true
  lastUiVersionCheckAt = now
  const controller = new AbortController()
  uiVersionAbort = controller
  const timeoutId = window.setTimeout(() => controller.abort(), UI_VERSION_TIMEOUT_MS)
  try {
    const h = await api.health(controller.signal)
    if (disposed || controller.signal.aborted) return
    const liveVer = typeof h?.version === 'string' ? h.version.trim() : ''
    if (!liveVer) return
    if (!loadedBundleVersion) {
      loadedBundleVersion = liveVer
      return
    }
    if (liveVer !== loadedBundleVersion) {
      uiReloadVersion.value = liveVer
      const st = serverUpdate.value
      if (st && (st.latest_version === liveVer || st.current_version !== liveVer)) {
        if (!offlineState.active && getToken()) {
          try {
            const nextSt = await api.serverUpdateStatus()
            if (!disposed) serverUpdate.value = nextSt
          } catch {
            if (!disposed) serverUpdate.value = null
          }
        } else {
          serverUpdate.value = null
        }
      }
    }
  } catch {
    /* 静默忽略瞬时网络波动 */
  } finally {
    window.clearTimeout(timeoutId)
    if (uiVersionAbort === controller) {
      uiVersionAbort = null
    }
    uiVersionCheckInFlight = false
  }
}

function onWindowFocus() {
  void checkServerUiVersion(false)
}

function onVisibilityChange() {
  if (!document.hidden) {
    void checkServerUiVersion(false)
  }
}

function onServerVersionEvent() {
  void checkServerUiVersion(true)
}

function resetServerUpdateState() {
  serverUpdateChecked = false
  serverUpdate.value = null
}

function dismissDesktopUpdate() {
  const ver = desktopUpdate.value?.version
  if (!ver) return
  dismissedDesktopVer.value = ver
  writeSessionKey(DISMISS_DESKTOP_KEY, ver)
}

function dismissServerUpdate() {
  const ver = serverUpdate.value?.latest_version
  if (!ver) return
  dismissedServerVer.value = ver
  writeSessionKey(DISMISS_SERVER_KEY, ver)
}

async function initUpdateChecks() {
  if (disposed || bare.value || localOffline || !getToken()) return
  if (tauriDesktop && !desktopUpdateChecked) {
    desktopUpdateChecked = true
    try {
      const st = await getUpdateStatus()
      if (!disposed && st) desktopUpdate.value = st
    } catch {
      /* 静默忽略 */
    }
    if (!disposed && !unlistenDesktopUpdate) {
      const unlisten = await listenDesktopUpdateAvailable((st) => {
        if (!disposed) desktopUpdate.value = st
      })
      if (disposed) {
        try {
          unlisten?.()
        } catch {
          /* ignore */
        }
      } else {
        unlistenDesktopUpdate = unlisten
      }
    }
  }
  if (!disposed && !offlineState.active && !serverUpdateChecked) {
    serverUpdateChecked = true
    try {
      const st = await api.serverUpdateStatus()
      if (!disposed) serverUpdate.value = st
    } catch {
      /* 静默忽略 */
    }
  }
}

function canPollImportant(): boolean {
  return !disposed && tauriDesktop && !bare.value && !localOffline && !offlineState.active && Boolean(getToken())
}

function onNotificationConfigChanged(e: Event) {
  const custom = e as CustomEvent<boolean>
  if (typeof custom.detail === 'boolean') {
    desktopNotificationsEnabled = custom.detail
    notificationConfigLoaded = true
  }
}

async function ensureNotificationConfig() {
  if (notificationConfigLoaded || !tauriDesktop) return
  notificationConfigLoaded = true
  try {
    const cfg = await getDesktopConfig()
    if (cfg && typeof cfg.notifications?.enabled === 'boolean') {
      desktopNotificationsEnabled = cfg.notifications.enabled
    }
  } catch {
    /* 读取失败保持默认开启，由后续切换或下次重启覆盖 */
  }
}

async function pollImportantForToast() {
  if (!canPollImportant() || importantPollInFlight) return
  importantPollInFlight = true
  try {
    if (!notificationConfigLoaded) {
      await ensureNotificationConfig()
    }
    if (!canPollImportant()) return
    const res = await api.important({ handled: '0', limit: 5 }, { skipCache: true })
    if (!canPollImportant()) return
    const items = Array.isArray(res.items) ? res.items : []
    const maxId = items.reduce((acc, item) => (item.id > acc ? item.id : acc), 0)

    if (lastNotifiedImportantId === null) {
      lastNotifiedImportantId = maxId
      return
    }

    const fresh = items.filter((item) => item.id > lastNotifiedImportantId!)
    if (!fresh.length) return
    lastNotifiedImportantId = Math.max(lastNotifiedImportantId, maxId)

    const isBackground = document.hidden || !document.hasFocus()
    if (!desktopNotificationsEnabled || !isBackground) return

    if (fresh.length === 1) {
      const item = fresh[0]
      const source = item.group_name || item.sender_name || '重要消息'
      const title = item.category ? `FlashHub · ${item.category}` : 'FlashHub · 重要消息'
      const content = (item.summary || item.text || '').trim()
      const body = (content ? `${source}：${content}` : source).slice(0, 140)
      void sendDesktopNotification(title, body)
    } else {
      const latest = fresh[0]
      const countLabel = fresh.length >= 5 ? '5+' : String(fresh.length)
      const title = `FlashHub · 收到 ${countLabel} 条新重要消息`
      const preview = (latest.summary || latest.text || '').trim()
      const body = (preview ? `最新：${preview}` : `共有 ${countLabel} 条未处理重要消息`).slice(0, 140)
      void sendDesktopNotification(title, body)
    }
  } catch {
    /* 静默忽略瞬时轮询异常 */
  } finally {
    importantPollInFlight = false
  }
}

function startImportantPoller() {
  if (!canPollImportant() || importantPollTimer !== null) return
  void pollImportantForToast()
  importantPollTimer = window.setInterval(() => {
    void pollImportantForToast()
  }, IMPORTANT_POLL_INTERVAL_MS)
}

function stopImportantPoller(resetState = false) {
  if (importantPollTimer !== null) {
    window.clearInterval(importantPollTimer)
    importantPollTimer = null
  }
  if (resetState) {
    lastNotifiedImportantId = null
    notificationConfigLoaded = false
  }
}

onMounted(() => {
  if (tauriDesktop) {
    window.addEventListener(DESKTOP_NOTIFICATION_CONFIG_EVENT, onNotificationConfigChanged)
    if (!bare.value && !localOffline && !offlineState.active && getToken()) {
      void syncDesktopSessionWithServer()
    }
  }
  if (!localOffline) {
    void checkServerUiVersion(true)
    window.addEventListener('focus', onWindowFocus)
    document.addEventListener('visibilitychange', onVisibilityChange)
    window.addEventListener(SERVER_VERSION_EVENT, onServerVersionEvent)
    uiVersionTimer = window.setInterval(() => {
      if (!document.hidden) {
        void checkServerUiVersion(false)
      }
    }, UI_VERSION_POLL_INTERVAL_MS)
  }
  void initUpdateChecks()
  startImportantPoller()
})

watch(
  () => [bare.value, offlineState.active] as const,
  ([isBare, isOffline]) => {
    if (isBare && !getToken()) {
      resetServerUpdateState()
      stopImportantPoller(true)
      return
    }
    if (isBare || isOffline) {
      stopImportantPoller(false)
      return
    }
    if (!isBare && !isOffline) {
      if (tauriDesktop && !localOffline && getToken()) {
        void syncDesktopSessionWithServer()
      }
      void initUpdateChecks()
      startImportantPoller()
    }
  },
)

onUnmounted(() => {
  disposed = true
  stopImportantPoller(true)
  if (!localOffline) {
    window.removeEventListener('focus', onWindowFocus)
    document.removeEventListener('visibilitychange', onVisibilityChange)
    window.removeEventListener(SERVER_VERSION_EVENT, onServerVersionEvent)
    if (uiVersionTimer !== null) {
      window.clearInterval(uiVersionTimer)
      uiVersionTimer = null
    }
    if (uiVersionAbort) {
      uiVersionAbort.abort()
      uiVersionAbort = null
    }
  }
  if (reloadResetTimer !== null) {
    window.clearTimeout(reloadResetTimer)
    reloadResetTimer = null
  }
  if (tauriDesktop) {
    window.removeEventListener(DESKTOP_NOTIFICATION_CONFIG_EVENT, onNotificationConfigChanged)
  }
  if (unlistenDesktopUpdate) {
    try {
      unlistenDesktopUpdate()
    } catch {
      /* ignore */
    }
    unlistenDesktopUpdate = null
  }
})

// 移动端导航抽屉：原生 dialog，showModal 自带 top-layer、Esc、焦点陷阱
const drawerEl = ref<HTMLDialogElement | null>(null)
function openDrawer() {
  drawerEl.value?.showModal()
}
function closeDrawer() {
  drawerEl.value?.close()
}
function onDrawerClick(e: MouseEvent) {
  if (e.target === drawerEl.value) closeDrawer()
}
watch(
  () => route.fullPath,
  () => {
    if (drawerEl.value?.open) closeDrawer()
  },
)

const currentLabel = computed(() => findNavLabel(route.path))
const offlineBannerText = computed(() =>
  offlineState.syncedAt
    ? `离线 · 最后同步 ${fmtTime(offlineState.syncedAt)}`
    : '离线 · 暂无本地缓存',
)

async function onRetryReconnect() {
  await retryReconnect()
}

async function onSwitchServer() {
  if (tauriDesktop) {
    try {
      await openServerSetup()
    } catch {
      void router.push('/setup')
    }
  } else {
    void router.push('/setup')
  }
}

function logout() {
  stopImportantPoller(true)
  resetServerUpdateState()
  void setToken('')
  void clearOfflineCache()
  router.push('/login')
}
</script>

<template>
  <div class="relative min-h-dvh pt-[var(--titlebar-h,0px)] md:h-dvh md:overflow-hidden">
    <div class="aurora" aria-hidden="true" />
    <DesktopTitlebar v-if="customTitlebarEnabled" />

    <div v-if="bare" class="relative z-10 min-h-[calc(100dvh-var(--titlebar-h,0px))] md:h-full md:overflow-y-auto">
      <div
        role="status"
        aria-live="polite"
        aria-atomic="true"
        class="pointer-events-none fixed inset-x-0 top-[calc(var(--titlebar-h,0px)+12px)] z-40 px-4"
      >
        <section
          v-if="showUiReloadBanner"
          class="pointer-events-auto glass update-banner mx-auto flex max-w-xl flex-wrap items-center justify-between gap-3 px-4 py-3"
        >
          <div class="flex min-w-0 flex-1 items-center gap-2.5">
            <RefreshCw class="h-4 w-4 shrink-0" style="color: var(--accent)" aria-hidden="true" />
            <p class="min-w-0 text-[13px] font-medium">
              服务端界面已更新至
              <span class="font-mono font-semibold">v{{ uiReloadVersion }}</span>，刷新即可使用新版
            </p>
          </div>
          <div class="flex shrink-0 flex-wrap items-center gap-2">
            <button
              type="button"
              class="btn btn-primary min-h-[38px] shrink-0 px-3.5"
              :disabled="reloadingUi"
              @click="reloadForNewUi"
            >
              <RefreshCw
                class="h-3.5 w-3.5 shrink-0"
                :class="{ 'animate-spin': reloadingUi }"
                aria-hidden="true"
              />
              <span>{{ reloadingUi ? '刷新中…' : '立即刷新' }}</span>
            </button>
            <button
              type="button"
              class="btn min-h-[38px] shrink-0 px-3"
              aria-label="稍后刷新新版界面"
              @click="dismissUiReload"
            >
              <X class="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
              <span>稍后</span>
            </button>
          </div>
        </section>
      </div>
      <RouterView />
    </div>

    <div
      v-else
      class="relative z-10 flex min-h-[calc(100dvh-var(--titlebar-h,0px))] md:h-full md:min-h-0 md:overflow-hidden"
    >
      <!-- 桌面侧栏 -->
      <aside
        class="hidden w-60 shrink-0 flex-col gap-2 px-3.5 pb-3.5 pt-2 md:flex md:h-full md:overflow-hidden"
      >
        <div class="glass mb-1 flex shrink-0 items-center gap-3 px-3.5 py-3">
          <img src="/icon-192.png?v=4" alt="" class="h-9 w-9 shrink-0 rounded-[10px]" />
          <div class="min-w-0 flex-1">
            <div class="whitespace-nowrap text-[14.5px] leading-5 font-semibold tracking-tight">
              FlashHub
            </div>
            <div v-if="isAdmin" class="mt-0.5 flex items-center gap-1.5">
              <span class="badge badge-accent">管理后台</span>
            </div>
            <div v-else class="mt-0.5 truncate text-[11px] muted">消息中枢</div>
          </div>
        </div>

        <nav class="glass flex min-h-0 flex-1 flex-col gap-1 overflow-y-auto p-2" :aria-label="isAdmin ? '管理后台导航' : '阅读端导航'">
          <RouterLink
            v-for="item in currentNav"
            :key="item.to"
            :to="item.to"
            class="glass-hover flex min-h-[40px] items-center gap-3 rounded-lg px-3 py-2 text-sm"
            active-class="nav-active"
          >
            <component :is="item.icon" class="h-4 w-4 shrink-0 opacity-75" aria-hidden="true" />
            <span>{{ item.label }}</span>
          </RouterLink>
        </nav>

        <div class="glass mt-auto flex shrink-0 flex-col gap-2 p-2.5">
          <RouterLink
            v-if="!isAdmin"
            to="/admin/overview"
            class="btn btn-primary min-h-[40px] w-full justify-between px-3.5"
          >
            <span class="inline-flex items-center gap-2">
              <ShieldCheck class="h-4 w-4 shrink-0" aria-hidden="true" />
              <span>管理后台</span>
              <span
                v-if="hasServerUpdate"
                class="inline-flex items-center rounded-full bg-white/20 px-1.5 py-0.5 text-[10px] leading-none font-semibold"
              >
                新版本
              </span>
            </span>
            <ArrowRight class="h-4 w-4 shrink-0" aria-hidden="true" />
          </RouterLink>
          <RouterLink
            v-else
            to="/app/feed"
            class="btn min-h-[40px] w-full justify-start gap-2 px-3.5"
          >
            <ArrowLeft class="h-4 w-4 shrink-0" aria-hidden="true" />
            <span>返回阅读端</span>
          </RouterLink>

          <div class="grid gap-1.5" :class="localOffline ? 'grid-cols-1' : 'grid-cols-2'">
            <button
              class="btn min-h-[36px] w-full min-w-0 justify-center gap-1.5 px-2.5 text-[12px]"
              type="button"
              :aria-label="`外观：${themeLabel}`"
              :title="`切换外观（当前：${themeLabel}）`"
              @click="cycleTheme"
            >
              <ThemeIcon />
              <span v-if="localOffline" class="whitespace-nowrap">外观：{{ themeLabel }}</span>
              <span v-else class="whitespace-nowrap">{{ themeShortLabel }}</span>
            </button>

            <button
              v-if="!localOffline"
              class="btn min-h-[36px] w-full min-w-0 justify-center gap-1.5 px-2.5 text-[12px]"
              type="button"
              aria-label="退出登录"
              title="退出登录"
              @click="logout"
            >
              <LogOut class="h-3.5 w-3.5 shrink-0 opacity-80" aria-hidden="true" />
              <span class="whitespace-nowrap">退出</span>
            </button>
          </div>
        </div>
      </aside>

      <div class="flex min-w-0 flex-1 flex-col md:h-full md:min-h-0">
        <!-- 移动顶栏 -->
        <header class="glass topbar mx-2 mt-2 flex items-center gap-1 rounded-2xl px-1.5 py-1 md:hidden">
          <template v-if="isAdmin">
            <RouterLink
              to="/app/feed"
              class="btn min-h-[44px] shrink-0 gap-1 border-0 bg-transparent px-2.5 text-[13px]"
              aria-label="返回阅读端"
            >
              <ArrowLeft class="h-4 w-4 shrink-0" aria-hidden="true" />
              <span>阅读端</span>
            </RouterLink>
            <div class="flex min-w-0 flex-1 items-center gap-1.5 px-1">
              <span class="badge badge-accent shrink-0">管理</span>
              <span class="truncate text-sm font-semibold">{{ currentLabel }}</span>
            </div>
            <button class="icon-btn" type="button" :aria-label="`外观：${themeLabel}`" @click="cycleTheme">
              <ThemeIcon />
            </button>
            <button class="icon-btn" type="button" aria-label="打开管理菜单" @click="openDrawer">
              <Menu class="h-5 w-5" aria-hidden="true" />
            </button>
          </template>
          <template v-else>
            <button class="icon-btn" type="button" aria-label="打开导航" @click="openDrawer">
              <Menu class="h-5 w-5" aria-hidden="true" />
            </button>
            <span class="min-w-0 flex-1 truncate px-1 text-sm font-semibold">{{ currentLabel }}</span>
            <button class="icon-btn" type="button" :aria-label="`外观：${themeLabel}`" @click="cycleTheme">
              <ThemeIcon />
            </button>
          </template>
        </header>

        <main
          class="min-w-0 flex-1 px-3 pt-3 md:min-h-0 md:flex-1 md:overflow-y-auto md:px-5 md:pt-2 md:pb-6"
          :class="isAdmin ? 'pb-8' : 'pb-28'"
        >
          <section
            v-if="offlineState.active"
            class="glass offline-banner mx-auto mb-4 flex max-w-4xl flex-wrap items-center justify-between gap-3 px-4 py-3"
            role="status"
            aria-live="polite"
            aria-atomic="true"
          >
            <div class="flex min-w-0 flex-1 items-start gap-2.5">
              <WifiOff class="mt-0.5 h-4 w-4 shrink-0" style="color: var(--warn)" aria-hidden="true" />
              <div class="min-w-0">
                <p class="text-[13px] font-medium" style="color: var(--warn)">
                  {{ offlineBannerText }}
                </p>
                <p v-if="offlineState.serverUrl" class="mt-0.5 truncate text-[12px] muted">
                  服务器 {{ offlineState.serverUrl }}
                </p>
                <p v-if="offlineState.reconnectFailed" class="mt-0.5 text-[12px]" style="color: var(--danger)">
                  仍无法连接服务器，请检查网络后重试
                </p>
              </div>
            </div>
            <div class="flex shrink-0 flex-wrap items-center gap-2">
              <button
                v-if="localOffline && tauriDesktop"
                class="btn offline-retry-btn shrink-0"
                type="button"
                @click="onSwitchServer"
              >
                <Server class="h-4 w-4 shrink-0" aria-hidden="true" />
                <span>切换服务器</span>
              </button>
              <button
                class="btn offline-retry-btn shrink-0"
                type="button"
                :disabled="offlineState.reconnecting"
                @click="onRetryReconnect"
              >
                <RefreshCw
                  class="h-4 w-4 shrink-0"
                  :class="{ 'animate-spin': offlineState.reconnecting }"
                  aria-hidden="true"
                />
                <span>{{ offlineState.reconnecting ? '连接中…' : '重试连接' }}</span>
              </button>
            </div>
          </section>

          <div role="status" aria-live="polite" aria-atomic="true">
            <section
              v-if="showUiReloadBanner"
              class="glass update-banner mx-auto mb-4 flex max-w-4xl flex-wrap items-center justify-between gap-3 px-4 py-3"
            >
              <div class="flex min-w-0 flex-1 items-center gap-2.5">
                <RefreshCw class="h-4 w-4 shrink-0" style="color: var(--accent)" aria-hidden="true" />
                <p class="min-w-0 text-[13px] font-medium">
                  服务端界面已更新至
                  <span class="font-mono font-semibold">v{{ uiReloadVersion }}</span>，刷新即可使用新版
                </p>
              </div>
              <div class="flex shrink-0 flex-wrap items-center gap-2">
                <button
                  type="button"
                  class="btn btn-primary min-h-[40px] shrink-0 px-3.5"
                  :disabled="reloadingUi"
                  @click="reloadForNewUi"
                >
                  <RefreshCw
                    class="h-3.5 w-3.5 shrink-0"
                    :class="{ 'animate-spin': reloadingUi }"
                    aria-hidden="true"
                  />
                  <span>{{ reloadingUi ? '刷新中…' : '立即刷新' }}</span>
                </button>
                <button
                  type="button"
                  class="btn min-h-[40px] shrink-0 px-3"
                  aria-label="稍后刷新新版界面"
                  @click="dismissUiReload"
                >
                  <X class="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
                  <span>稍后</span>
                </button>
              </div>
            </section>
          </div>

          <div role="status" aria-live="polite" aria-atomic="true">
            <section
              v-if="showDesktopUpdateBanner"
              class="glass update-banner mx-auto mb-4 flex max-w-4xl flex-wrap items-center justify-between gap-3 px-4 py-3"
            >
              <div class="flex min-w-0 flex-1 items-center gap-2.5">
                <Download class="h-4 w-4 shrink-0" style="color: var(--accent)" aria-hidden="true" />
                <p class="min-w-0 truncate text-[13px] font-medium">
                  桌面客户端发现新版本
                  <span class="font-mono font-semibold">v{{ desktopUpdate?.version }}</span>
                </p>
              </div>
              <div class="flex shrink-0 flex-wrap items-center gap-2">
                <RouterLink to="/app/me" class="btn btn-primary min-h-[40px] shrink-0 px-3.5">
                  立即更新
                </RouterLink>
                <button
                  type="button"
                  class="btn min-h-[40px] shrink-0 px-3"
                  aria-label="稍后提醒客户端更新"
                  @click="dismissDesktopUpdate"
                >
                  <X class="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
                  <span>稍后</span>
                </button>
              </div>
            </section>
          </div>

          <div role="status" aria-live="polite" aria-atomic="true">
            <section
              v-if="showServerUpdateBanner"
              class="glass update-banner mx-auto mb-4 flex max-w-4xl flex-wrap items-center justify-between gap-3 px-4 py-3"
            >
              <div class="flex min-w-0 flex-1 items-center gap-2.5">
                <Sparkles class="h-4 w-4 shrink-0" style="color: var(--accent)" aria-hidden="true" />
                <p class="min-w-0 truncate text-[13px] font-medium">
                  服务端发现新版本
                  <span class="font-mono font-semibold">v{{ serverUpdate?.latest_version }}</span>
                </p>
              </div>
              <div class="flex shrink-0 flex-wrap items-center gap-2">
                <RouterLink to="/admin/settings?tab=system" class="btn btn-primary min-h-[40px] shrink-0 px-3.5">
                  去更新
                </RouterLink>
                <button
                  type="button"
                  class="btn min-h-[40px] shrink-0 px-3"
                  aria-label="稍后提醒服务端更新"
                  @click="dismissServerUpdate"
                >
                  <X class="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
                  <span>稍后</span>
                </button>
              </div>
            </section>
          </div>

          <RouterView />
        </main>
      </div>

      <!-- 移动底部主入口：仅阅读端显示 4 个高频入口 -->
      <nav v-if="!isAdmin" class="glass dock md:hidden" aria-label="主导航">
        <RouterLink
          v-for="item in appDockNav"
          :key="item.to"
          :to="item.to"
          class="dock-item"
          active-class="nav-active"
        >
          <component :is="item.icon" class="h-[21px] w-[21px] shrink-0" aria-hidden="true" />
          <span>{{ item.label }}</span>
        </RouterLink>
      </nav>
    </div>

    <!-- 导航抽屉 -->
    <dialog ref="drawerEl" class="drawer" :aria-label="isAdmin ? '管理后台导航' : '导航'" @click="onDrawerClick">
      <div class="drawer-panel glass">
        <div class="mb-1 flex items-center gap-3 px-2 py-2">
          <img src="/icon-192.png?v=4" alt="" class="h-9 w-9 shrink-0 rounded-[10px]" />
          <div class="min-w-0 flex-1">
            <div class="whitespace-nowrap text-[14.5px] leading-5 font-semibold tracking-tight">
              FlashHub
            </div>
            <div v-if="isAdmin" class="mt-0.5 flex items-center gap-1.5">
              <span class="badge badge-accent">管理后台</span>
            </div>
            <div v-else class="mt-0.5 truncate text-[11px] muted">消息中枢</div>
          </div>
        </div>

        <nav class="flex flex-col gap-1" :aria-label="isAdmin ? '管理后台菜单' : '阅读端菜单'">
          <RouterLink
            v-for="item in currentNav"
            :key="item.to"
            :to="item.to"
            class="glass-hover flex min-h-[44px] items-center gap-3 rounded-xl px-3 py-2.5 text-sm"
            active-class="nav-active"
          >
            <component :is="item.icon" class="h-[18px] w-[18px] shrink-0 opacity-75" aria-hidden="true" />
            <span>{{ item.label }}</span>
          </RouterLink>
        </nav>

        <div class="mt-auto flex flex-col gap-2 pt-3">
          <RouterLink
            v-if="!isAdmin"
            to="/admin/overview"
            class="btn btn-primary min-h-[44px] w-full justify-between px-3.5"
          >
            <span class="inline-flex items-center gap-2">
              <ShieldCheck class="h-4 w-4 shrink-0" aria-hidden="true" />
              <span>管理后台</span>
              <span
                v-if="hasServerUpdate"
                class="inline-flex items-center rounded-full bg-white/20 px-1.5 py-0.5 text-[10px] leading-none font-semibold"
              >
                新版本
              </span>
            </span>
            <ArrowRight class="h-4 w-4 shrink-0" aria-hidden="true" />
          </RouterLink>
          <RouterLink
            v-else
            to="/app/feed"
            class="btn min-h-[44px] w-full justify-start gap-2 px-3.5"
          >
            <ArrowLeft class="h-4 w-4 shrink-0" aria-hidden="true" />
            <span>返回阅读端</span>
          </RouterLink>

          <div class="grid gap-2" :class="localOffline ? 'grid-cols-1' : 'grid-cols-2'">
            <button
              class="btn min-h-[44px] w-full min-w-0 justify-center gap-1.5 px-3 text-[13px]"
              type="button"
              :aria-label="`外观：${themeLabel}`"
              :title="`切换外观（当前：${themeLabel}）`"
              @click="cycleTheme"
            >
              <ThemeIcon />
              <span v-if="localOffline" class="whitespace-nowrap">外观：{{ themeLabel }}</span>
              <span v-else class="whitespace-nowrap">{{ themeShortLabel }}</span>
            </button>

            <button
              v-if="!localOffline"
              class="btn min-h-[44px] w-full min-w-0 justify-center gap-1.5 px-3 text-[13px]"
              type="button"
              aria-label="退出登录"
              title="退出登录"
              @click="logout"
            >
              <LogOut class="h-4 w-4 shrink-0 opacity-80" aria-hidden="true" />
              <span class="whitespace-nowrap">退出</span>
            </button>
          </div>
        </div>
      </div>
    </dialog>
  </div>
</template>
