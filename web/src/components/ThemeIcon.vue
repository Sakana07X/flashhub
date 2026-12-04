<script setup lang="ts">
import { computed } from 'vue'
import { Monitor, Moon, Sun } from 'lucide-vue-next'
import { themeState } from '../theme'

// 太阳 = 浅色，月亮 = 深色，显示器 = 跟随系统；三态与选择顺序一致
const icon = computed(() =>
  themeState.value === 'light' ? Sun : themeState.value === 'dark' ? Moon : Monitor,
)
</script>

<template>
  <component :is="icon" class="h-[18px] w-[18px] shrink-0" aria-hidden="true" />
</template>
