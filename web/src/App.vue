<script setup lang="ts">
import { computed } from 'vue'
import { RouterLink, RouterView, useRoute, useRouter } from 'vue-router'
import { setToken } from './api'

const route = useRoute()
const router = useRouter()
const bare = computed(() => route.meta.bare === true)

const nav = [
  { to: '/dashboard', label: '看板', icon: '◐' },
  { to: '/inbox', label: '消息', icon: '◧' },
  { to: '/sources', label: '来源', icon: '◈' },
  { to: '/personas', label: '角色', icon: '❖' },
  { to: '/rules', label: '规则', icon: '⚑' },
  { to: '/pushes', label: '推送', icon: '◉' },
  { to: '/settings', label: '设置', icon: '⚙' },
]

function logout() {
  setToken('')
  router.push('/login')
}
</script>

<template>
  <div class="relative min-h-full">
    <div class="aurora" aria-hidden="true" />

    <RouterView v-if="bare" />

    <div v-else class="relative z-10 flex min-h-screen">
      <!-- 桌面侧栏 -->
      <aside class="hidden w-60 shrink-0 flex-col gap-2 p-4 md:flex">
        <div class="glass mb-2 flex items-center gap-3 px-4 py-3">
          <div
            class="grid h-9 w-9 place-items-center rounded-xl text-sm font-bold text-[#08090d]"
            style="background: linear-gradient(135deg, #7c6cff, #22d3ee)"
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
            active-class="bg-white/10 border border-white/15"
          >
            <span class="w-4 text-center opacity-70">{{ item.icon }}</span>
            <span>{{ item.label }}</span>
          </RouterLink>
        </nav>

        <div class="glass mt-auto p-3">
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
          active-class="text-[#f5f7fa] bg-white/10"
        >
          <span class="text-base leading-none">{{ item.icon }}</span>
          <span>{{ item.label }}</span>
        </RouterLink>
      </nav>
    </div>
  </div>
</template>
