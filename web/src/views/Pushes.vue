<script setup lang="ts">
import { computed, onMounted, ref, watch } from 'vue'
import { useRoute } from 'vue-router'
import { api, fmtTime, type PushRow } from '../api'
import {
  isNetworkError,
  loadOfflineSnapshot,
  markOffline,
  markOnline,
  offlineState,
} from '../offline'

const route = useRoute()
const isAdmin = computed(() => route.meta.area === 'admin')

const items = ref<PushRow[]>([])
const outs = ref<any[]>([])
const offlineMode = ref(false)
const loading = ref(true)
const testing = ref(false)
const testMsg = ref('')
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

function kindLabel(k: string) {
  if (k === 'push') return '推送'
  if (k === 'qa') return '问答'
  return k
}

async function applyOfflineFallback() {
  markOffline()
  offlineMode.value = true
  err.value = ''
  outs.value = []
  const snap = await loadOfflineSnapshot()
  items.value = snap?.pushes ?? []
}

async function load() {
  loading.value = true
  err.value = ''
  if (offlineState.active) {
    await applyOfflineFallback()
    loading.value = false
    return
  }

  if (isAdmin.value) {
    const [a, b] = await Promise.allSettled([api.pushes(), api.outbound()])
    if (a.status === 'rejected' && isNetworkError(a.reason)) {
      await applyOfflineFallback()
      loading.value = false
      return
    }

    offlineMode.value = false
    markOnline()
    if (a.status === 'fulfilled') {
      items.value = a.value.items
    } else {
      err.value = (a.reason as any)?.message || '推送列表加载失败'
    }
    if (b.status === 'fulfilled') {
      outs.value = (b.value as any).items ?? []
    }
  } else {
    outs.value = []
    try {
      const a = await api.pushes()
      offlineMode.value = false
      markOnline()
      items.value = a.items
    } catch (e: any) {
      if (isNetworkError(e)) {
        await applyOfflineFallback()
      } else {
        err.value = e?.message || '推送列表加载失败'
      }
    }
  }
  loading.value = false
}

async function sendTest() {
  if (offlineMode.value || offlineState.active) return
  testing.value = true
  testMsg.value = ''
  try {
    const r = await api.pushTest()
    testMsg.value = '已入队 #' + r.id + '，5 秒后自动刷新结果'
    setTimeout(() => void load(), 5000)
  } catch (e: any) {
    if (isNetworkError(e)) {
      await applyOfflineFallback()
      testMsg.value = '当前处于离线状态，无法发送测试推送'
    } else {
      testMsg.value = e?.message || '测试推送失败'
    }
  } finally {
    testing.value = false
  }
}

watch(
  () => offlineState.active,
  (active, prev) => {
    if (prev && !active) {
      void load()
    }
  },
)

watch(isAdmin, () => {
  void load()
})

onMounted(load)
</script>

<template>
  <div class="mx-auto max-w-3xl space-y-3 stagger">
    <header class="flex items-end justify-between gap-3">
      <div>
        <h1 class="text-xl font-semibold tracking-tight">{{ isAdmin ? '推送管理' : '推送记录' }}</h1>
        <p class="text-[12px] muted">
          {{ isAdmin ? '队列、发送记录与出站审计' : '重要消息触达记录' }}
        </p>
      </div>
      <div class="flex gap-2">
        <button
          v-if="isAdmin"
          class="btn min-h-[44px]"
          :disabled="testing || offlineMode || offlineState.active"
          @click="sendTest"
        >
          {{ offlineMode || offlineState.active ? '发送测试推送（离线不可用）' : testing ? '发送中…' : '发送测试推送' }}
        </button>
        <button class="btn min-h-[44px]" :disabled="loading" @click="load">刷新</button>
      </div>
    </header>

    <p v-if="offlineMode" class="glass px-4 py-3 text-[13px]" style="color: var(--warn)">
      当前离线，仅展示本地缓存的推送队列（共 {{ items.length }} 条）
    </p>
    <p v-if="testMsg" class="glass px-4 py-3 text-[13px]">{{ testMsg }}</p>
    <p v-if="err" class="glass px-4 py-3 text-[13px]" style="color: var(--danger)">{{ err }}</p>

    <div v-if="!items.length && !loading" class="glass px-6 py-12 text-center">
      <p class="text-sm">{{ offlineMode ? '暂无本地缓存的推送记录' : '还没有推送' }}</p>
      <p class="mt-2 text-[12px] muted">
        {{
          offlineMode
            ? '恢复网络连接后会自动同步最近 200 条推送记录到本地。'
            : isAdmin
              ? '被判定为重要的消息会进入推送队列；也可以点右上角发一条测试推送自检链路。'
              : '被判定为重要的消息触发推送后，会在这里保留触达记录。'
        }}
      </p>
    </div>

    <article v-for="p in items" :key="p.id" class="glass lift px-4 py-3">
      <div class="flex items-center gap-2">
        <span :class="statusClass(p.status)">{{ p.status }}</span>
        <span class="badge">{{ p.kind }}</span>
        <span class="ml-auto text-[11px] muted">
          {{ fmtTime(p.sent_at || p.created_at) }}
        </span>
      </div>
      <p class="mt-2 text-[13px] leading-6 whitespace-pre-wrap">{{ summary(p.payload) }}</p>
      <p v-if="p.retry" class="mt-1 text-[11px]" style="color: var(--warn)">重试 {{ p.retry }} 次</p>
    </article>

    <template v-if="isAdmin">
      <h2 class="pt-3 text-[13px] font-medium">最近发送 · 出站审计</h2>
      <p v-if="!outs.length" class="glass px-4 py-6 text-center text-[12px] muted">
        {{ offlineMode ? '离线模式下暂不展示实时出站审计' : '还没有主动发出过消息' }}
      </p>
      <article v-for="o in outs" :key="o.id" class="glass lift px-4 py-3">
        <div class="flex items-center gap-2">
          <span :class="statusClass(o.status)">{{ o.status === 'sent' ? '已送达' : '失败' }}</span>
          <span class="badge">{{ kindLabel(o.kind) }}</span>
          <span class="text-[11px] muted">{{ o.target }}</span>
          <span v-if="o.msg_id" class="text-[11px] muted">#{{ o.msg_id }}</span>
          <span class="ml-auto text-[11px] muted">{{ fmtTime(o.created_at) }}</span>
        </div>
        <p class="mt-2 text-[13px] leading-6 whitespace-pre-wrap">{{ o.text }}</p>
        <p v-if="o.error" class="mt-1 text-[11px]" style="color: var(--danger)">{{ o.error }}</p>
      </article>
    </template>
  </div>
</template>
