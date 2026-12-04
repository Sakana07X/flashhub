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
    <div class="grid-layer" aria-hidden="true" />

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
            <span class="w-4 text-center opacity-70">{{ item.icon }}</span>
            <span>{{ item.label }}</span>
          </RouterLink>
        </nav>

        <div class="glass mt-auto p-3">
          <button class="btn mb-2 w-full" @click="cycleTheme">{{ themeLabel }}</button>
        <button class="btn w-full" @click="logout">退出登录</button>
        </div>
      </aside>

      <!-- 内容区 -->
      <main class="min-w-0 flex-1 px-4 pt-4 pb-24 md:pb-6 md:pr-6">
        <RouterView />
      </main>

      <!-- 移动底部导航 -->
      <nav
        class="glass fixed inset-x-3 bottom-3 z-20 flex items-center justify-around px-2 py-2 md:hidden"
      >
        <RouterLink
          v-for="item in nav"
          :key="item.to"
          :to="item.to"
          class="flex flex-1 flex-col items-center gap-0.5 rounded-lg py-1 text-[11px] muted"
          active-class="nav-active"
        >
          <span class="text-base leading-none">{{ item.icon }}</span>
          <span>{{ item.label }}</span>
        </RouterLink>
      </nav>
    </div>
  </div>
</template>
