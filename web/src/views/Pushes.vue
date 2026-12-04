<script setup lang="ts">
import { onMounted, ref } from 'vue'
import { api, fmtTime, type PushRow } from '../api'

const items = ref<PushRow[]>([])
const loading = ref(true)
const err = ref('')

function summary(p: any): string {
  if (!p) return ''
  if (typeof p === 'string') return p
  return p.summary || p.text || JSON.stringify(p)
}

function statusClass(s: string) {
  if (s === 'sent') return 'badge badge-ok'
  if (s === 'failed') return 'badge badge-danger'
  return 'badge badge-warn'
}

async function load() {
  loading.value = true
  err.value = ''
  try {
    const res = await api.pushes()
    items.value = res.items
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
        <h1 class="text-xl font-semibold tracking-tight">推送</h1>
        <p class="text-[12px] muted">队列与发送记录</p>
      </div>
      <button class="btn" :disabled="loading" @click="load">刷新</button>
    </header>

    <p v-if="err" class="glass px-4 py-3 text-[13px]" style="color: #ff7b7b">{{ err }}</p>

    <div v-if="!items.length && !loading" class="glass px-6 py-12 text-center">
      <p class="text-sm">还没有推送</p>
      <p class="mt-2 text-[12px] muted">被判定为重要的消息会进入推送队列。</p>
    </div>

    <article v-for="p in items" :key="p.id" class="glass px-4 py-3">
      <div class="flex items-center gap-2">
        <span :class="statusClass(p.status)">{{ p.status }}</span>
        <span class="badge">{{ p.kind }}</span>
        <span class="ml-auto text-[11px] muted">
          {{ fmtTime(p.sent_at || p.created_at) }}
        </span>
      </div>
      <p class="mt-2 text-[13px] leading-6 whitespace-pre-wrap">{{ summary(p.payload) }}</p>
      <p v-if="p.retry" class="mt-1 text-[11px]" style="color: #fbbf24">
        重试 {{ p.retry }} 次
      </p>
    </article>
  </div>
</template>
