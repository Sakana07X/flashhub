<script setup lang="ts">
import { onMounted, onUnmounted, ref } from 'vue'
import { Maximize2, Minimize2, Minus, X } from 'lucide-vue-next'
import {
  windowClose,
  windowIsMaximized,
  windowMinimize,
  windowStartDragging,
  windowToggleMaximize,
} from '../desktop'

defineProps<{
  bare?: boolean
}>()

const maximized = ref(false)
let resizeRaf: number | null = null

async function refreshMaximized() {
  maximized.value = await windowIsMaximized()
}

function onWindowResize() {
  if (resizeRaf !== null) return
  resizeRaf = window.requestAnimationFrame(() => {
    resizeRaf = null
    void refreshMaximized()
  })
}

function onDragMouseDown(e: MouseEvent) {
  if (e.button !== 0 || e.detail > 1) return
  const target = e.target as HTMLElement | null
  if (target?.closest('button, a, input, [data-no-drag]')) return
  void windowStartDragging()
}

async function onToggleMaximize() {
  maximized.value = await windowToggleMaximize()
}

async function onMinimize() {
  await windowMinimize()
}

async function onClose() {
  await windowClose()
}

onMounted(() => {
  void refreshMaximized()
  window.addEventListener('resize', onWindowResize, { passive: true })
})

onUnmounted(() => {
  window.removeEventListener('resize', onWindowResize)
  if (resizeRaf !== null) {
    window.cancelAnimationFrame(resizeRaf)
    resizeRaf = null
  }
})
</script>

<template>
  <div
    class="desktop-titlebar"
    role="group"
    aria-label="窗口标题栏"
    @mousedown="onDragMouseDown"
    @dblclick="onToggleMaximize"
  >
    <div class="desktop-titlebar-drag">
      <div v-if="bare" class="flex items-center gap-2 pl-3.5 select-none">
        <img src="/icon-192.png?v=4" alt="" class="h-4 w-4 shrink-0 rounded-[4px]" />
        <span class="text-[12px] font-semibold tracking-tight dim">FlashHub</span>
      </div>
    </div>

    <div
      class="desktop-titlebar-controls"
      role="group"
      aria-label="窗口控制"
      data-no-drag
      @dblclick.stop
    >
      <button
        type="button"
        class="desktop-titlebar-btn"
        aria-label="最小化"
        title="最小化"
        @click="onMinimize"
      >
        <Minus class="h-[13.5px] w-[13.5px]" aria-hidden="true" />
      </button>
      <button
        type="button"
        class="desktop-titlebar-btn"
        :aria-label="maximized ? '还原窗口' : '最大化窗口'"
        :title="maximized ? '还原' : '最大化'"
        @click="onToggleMaximize"
      >
        <Minimize2 v-if="maximized" class="h-[13.5px] w-[13.5px]" aria-hidden="true" />
        <Maximize2 v-else class="h-[13.5px] w-[13.5px]" aria-hidden="true" />
      </button>
      <button
        type="button"
        class="desktop-titlebar-btn desktop-titlebar-close"
        aria-label="收起到托盘"
        title="收起到托盘"
        @click="onClose"
      >
        <X class="h-3.5 w-3.5" aria-hidden="true" />
      </button>
    </div>
  </div>
</template>
