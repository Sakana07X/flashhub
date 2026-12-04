<script setup lang="ts">
import { computed, onMounted, ref } from 'vue'
import { api } from '../api'

const data = ref<any>(null)
const loading = ref(true)
const err = ref('')

const LABELS: Record<string, string> = {
  server: '服务',
  llm: '模型',
  onebot: 'QQ 通道',
  push: '推送',
  filter: '过滤',
  owner_qq: '主人 QQ',
  vision: '识图',
  version: '版本',
}

const ORDER = ['server', 'onebot', 'llm', 'vision', 'filter', 'push', 'owner_qq', 'version']

const blocks = computed(() => {
  const d = data.value
  if (!d) return []
  const keys = Object.keys(d).filter((k) => k !== 'ok')
  keys.sort((a, b) => {
    const ia = ORDER.indexOf(a)
    const ib = ORDER.indexOf(b)
    return (ia < 0 ? 99 : ia) - (ib < 0 ? 99 : ib)
  })
  return keys.map((k) => ({ key: k, label: LABELS[k] || k, value: d[k] }))
})

async function load() {
  loading.value = true
  err.value = ''
  try {
    data.value = await api.settings()
  } catch (e: any) {
    err.value = e?.message || '加载失败'
  } finally {
    loading.value = false
  }
}

onMounted(load)
</script>

<template>
  <div class="mx-auto max-w-3xl space-y-3">
    <header class="flex items-end justify-between gap-3">
      <div>
        <h1 class="text-xl font-semibold tracking-tight">设置</h1>
        <p class="text-[12px] muted">服务端配置概览，敏感字段已脱敏</p>
      </div>
      <button class="btn" :disabled="loading" @click="load">刷新</button>
    </header>

    <p v-if="err" class="glass px-4 py-3 text-[13px]" style="color: #ff7b7b">{{ err }}</p>

    <div v-if="loading && !data" class="glass px-4 py-8 text-center text-[12px] muted">
      加载中…
    </div>

    <section v-for="b in blocks" :key="b.key" class="glass px-4 py-3">
      <h2 class="mb-1.5 flex items-baseline gap-2">
        <span class="text-[13px] font-medium">{{ b.label }}</span>
        <code class="text-[10px] muted">{{ b.key }}</code>
      </h2>
      <pre
        v-if="typeof b.value === 'object' && b.value !== null"
        class="overflow-x-auto font-mono text-[12px] leading-6 whitespace-pre-wrap muted"
        >{{ JSON.stringify(b.value, null, 2) }}</pre
      >
      <p v-else class="font-mono text-[12.5px]">{{ b.value }}</p>
    </section>
  </div>
</template>
