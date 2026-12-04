<script setup lang="ts">
import { computed, ref } from 'vue'
import { RouterLink, RouterView, useRoute, useRouter } from 'vue-router'
import { setToken } from './api'
import { installViewTransitions, nav } from './nav'
import { applyTheme, readTheme, type Theme } from './theme'

const route = useRoute()
const router = useRouter()

// 路由切走动 View Transitions；不支持或用户要求减少动效时自动降级
installViewTransitions(router)
const bare = computed(() => route.meta.bare === true)

// 导航表在 nav.ts，路由方向判定与桌面/移动两套导航共用同一份

// 外观：跟随系统 → 浅色 → 深色 循环；选择写 localStorage，首屏由 index.html 内联脚本套用
const theme = ref<Theme>(readTheme())
const themeLabel = computed(() =>
  theme.value === 'system' ? '外观：跟随系统' : theme.value === 'light' ? '外观：浅色' : '外观：深色',
)

function cycleTheme() {
  const order: Theme[] = ['system', 'light', 'dark']
  const next = order[(order.indexOf(theme.value) + 1) % order.length]
  theme.value = next
  applyTheme(next)
}

function logout() {
  setToken('')
  router.push('/login')
}
</script>

<template>
  <div class="relative min-h-full">
    <div class="aurora" aria-hidden="true" />

    <RouterView v-if="bare" />

    <div v-else class="relative z-10 flex min-h-dvh">
      <!-- 桌面侧栏 -->
      <aside class="hidden w-60 shrink-0 flex-col gap-2 p-4 md:flex">
        <div class="glass mb-2 flex items-center gap-3 px-4 py-3">
          <div
            class="grid h-9 w-9 place-items-center rounded-xl text-sm font-bold text-[var(--accent-ink)]"
            style="background: linear-gradient(135deg, var(--accent), var(--accent-alt))"
          >
            ih
          </div>
          <div class="min-w-0">
            <div class="truncate text-sm font-semibold">im-hub</div>
            <div class="truncate text-[11px] muted">消息中枢</div>
          </div>
        </div>

        <nav class="glass flex flex-col gap-1 p-2">
          <RouterLink
            v-for="item in nav"
            :key="item.to"
            :to="item.to"
            class="glass-hover flex items-center gap-3 rounded-lg px-3 py-2 text-sm"
            active-class="nav-active"
          >
            <component :is="item.icon" class="h-4 w-4 shrink-0 opacity-75" aria-hidden="true" />
            <span>{{ item.label }}</span>
          </RouterLink>
        </nav>

        <div class="glass mt-auto p-3">
          <button class="btn mb-2 w-full gap-2" @click="cycleTheme">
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
            <span>{{ themeLabel }}</span>
          </button>
        <button class="btn w-full" @click="logout">退出登录</button>
        </div>
      </aside>

      <!-- 内容区 -->
      <main class="min-w-0 flex-1 px-4 pt-4 pb-28 md:pb-6 md:pr-6">
        <RouterView />
      </main>

      <!-- 移动底部导航 -->
      <nav
        class="glass fixed inset-x-2 z-20 flex items-center justify-around rounded-2xl px-1 py-1.5 md:hidden"
        style="bottom: max(8px, env(safe-area-inset-bottom))"
      >
        <RouterLink
          v-for="item in nav"
          :key="item.to"
          :to="item.to"
          class="flex shrink-0 flex-col items-center gap-1 rounded-xl px-1.5 py-1 text-[10.5px] leading-none muted"
          active-class="nav-active"
        >
          <component :is="item.icon" class="h-[18px] w-[18px] shrink-0" aria-hidden="true" />
          <span class="whitespace-nowrap">{{ item.label }}</span>
        </RouterLink>
      </nav>
    </div>
  </div>
</template>
