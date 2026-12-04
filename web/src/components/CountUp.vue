<script setup lang="ts">
import { onBeforeUnmount, onMounted, ref, watch } from 'vue'

const props = withDefaults(defineProps<{ value: number; duration?: number }>(), { duration: 320 })

const shown = ref(0)
let raf = 0

function run(to: number) {
  cancelAnimationFrame(raf)
  const reduce = window.matchMedia('(prefers-reduced-motion: reduce)').matches
  const dur = reduce ? 0 : props.duration
  const from = shown.value
  if (dur === 0 || from === to) {
    shown.value = to
    return
  }
  const t0 = performance.now()
  const step = (t: number) => {
    const p = Math.min(1, (t - t0) / dur)
    const eased = 1 - Math.pow(1 - p, 3)
    shown.value = Math.round(from + (to - from) * eased)
    if (p < 1) raf = requestAnimationFrame(step)
  }
  raf = requestAnimationFrame(step)
}

watch(() => props.value, (v) => run(v))
onMounted(() => run(props.value))
onBeforeUnmount(() => cancelAnimationFrame(raf))
</script>

<template>
  <span class="tabular-nums">{{ shown }}</span>
</template>
