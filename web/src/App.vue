<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { RouterLink, RouterView, useRoute, useRouter } from 'vue-router'
import {
  ArrowLeft,
  ArrowRight,
  Menu,
  RefreshCw,
  Server,
  ShieldCheck,
  WifiOff,
} from 'lucide-vue-next'
import { fmtTime, setToken } from './api'
import { isTauriEnv, openServerSetup } from './desktop'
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
import { cycleTheme, themeLabel } from './theme'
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
    await openServerSetup()
  } else {
    void router.push('/setup')
  }
}

function logout() {
  setToken('')
  void clearOfflineCache()
  router.push('/login')
}
</script>

<template>
  <div class="relative min-h-dvh">
    <div class="aurora" aria-hidden="true" />

    <RouterView v-if="bare" />

    <div v-else class="relative z-10 flex min-h-dvh">
      <!-- 桌面侧栏 -->
      <aside class="hidden w-60 shrink-0 flex-col gap-2 p-4 md:flex">
        <div class="glass mb-2 flex items-center gap-3 px-4 py-3">
          <img src="/icon-192.png?v=4" alt="" class="h-9 w-9 shrink-0 rounded-[10px]" />
          <div class="min-w-0 flex-1">
            <div class="flex items-center gap-1.5">
              <span class="truncate text-sm font-semibold">FlashHub</span>
              <span v-if="isAdmin" class="badge badge-accent">管理后台</span>
            </div>
            <div class="truncate text-[11px] muted">
              {{ isAdmin ? '服务运维与配置' : '消息中枢' }}
            </div>
          </div>
        </div>

        <nav class="glass flex flex-col gap-1 p-2" :aria-label="isAdmin ? '管理后台导航' : '阅读端导航'">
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

        <div class="glass mt-auto flex flex-col gap-2 p-3">
          <RouterLink
            v-if="!isAdmin"
            to="/admin/overview"
            class="btn btn-primary min-h-[42px] w-full justify-between px-3.5"
          >
            <span class="inline-flex items-center gap-2">
              <ShieldCheck class="h-4 w-4 shrink-0" aria-hidden="true" />
              <span>管理后台</span>
            </span>
            <ArrowRight class="h-4 w-4 shrink-0" aria-hidden="true" />
          </RouterLink>
          <RouterLink
            v-else
            to="/app/feed"
            class="btn min-h-[42px] w-full justify-start gap-2 px-3.5"
          >
            <ArrowLeft class="h-4 w-4 shrink-0" aria-hidden="true" />
            <span>返回阅读端</span>
          </RouterLink>

          <button
            class="btn inline-flex min-h-[40px] w-full items-center justify-start gap-2"
            type="button"
            :aria-label="`外观：${themeLabel}`"
            @click="cycleTheme"
          >
            <ThemeIcon />
            <span>外观：{{ themeLabel }}</span>
          </button>

          <button
            v-if="!localOffline"
            class="btn min-h-[40px] w-full"
            type="button"
            @click="logout"
          >
            退出登录
          </button>
        </div>
      </aside>

      <div class="flex min-w-0 flex-1 flex-col">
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
          class="min-w-0 flex-1 px-3 pt-3 md:px-4 md:pt-4 md:pb-6 md:pr-6"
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
            <div class="flex items-center gap-1.5">
              <span class="truncate text-sm font-semibold">FlashHub</span>
              <span v-if="isAdmin" class="badge badge-accent">管理后台</span>
            </div>
            <div class="truncate text-[11px] muted">
              {{ isAdmin ? '服务运维与配置' : '消息中枢' }}
            </div>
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

          <button
            class="btn inline-flex min-h-[44px] w-full items-center justify-start gap-2"
            type="button"
            :aria-label="`外观：${themeLabel}`"
            @click="cycleTheme"
          >
            <ThemeIcon />
            <span>外观：{{ themeLabel }}</span>
          </button>

          <button
            v-if="!localOffline"
            class="btn min-h-[44px] w-full"
            type="button"
            @click="logout"
          >
            退出登录
          </button>
        </div>
      </div>
    </dialog>
  </div>
</template>
