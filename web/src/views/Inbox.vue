<script setup lang="ts">
import { onMounted, ref, watch } from 'vue'
import { RouterLink } from 'vue-router'
import { api, fmtTime, type ImportantRow, type MessageRow, type SourceRow } from '../api'
import {
  isNetworkError,
  loadOfflineSnapshot,
  markOffline,
  markOnline,
  offlineState,
} from '../offline'

const items = ref<MessageRow[]>([])
const cachedImportant = ref<ImportantRow[]>([])
const sources = ref<SourceRow[]>([])
const q = ref('')
const source = ref('')
const cursor = ref<number | null>(null)
const offlineMode = ref(false)
const loading = ref(false)
const err = ref('')

async function applyOfflineFallback() {
  markOffline()
  offlineMode.value = true
  err.value = ''
  items.value = []
  cursor.value = null
  const snap = await loadOfflineSnapshot()
  cachedImportant.value = snap?.important ?? []
}

async function load(reset = false) {
  if (loading.value) return
  loading.value = true
  err.value = ''
  if (offlineState.active) {
    await applyOfflineFallback()
    loading.value = false
    return
  }
  try {
    const res = await api.messages({
      q: q.value.trim(),
      source: source.value,
      before: reset ? undefined : cursor.value || undefined,
      limit: 30,
    })
    offlineMode.value = false
    markOnline()
    items.value = reset ? res.items : [...items.value, ...res.items]
    cursor.value = res.next_before
  } catch (e: any) {
    if (isNetworkError(e)) {
      await applyOfflineFallback()
    } else {
      err.value = e?.message || '加载失败'
    }
  } finally {
    loading.value = false
  }
}

async function loadSources() {
  if (offlineMode.value || offlineState.active) return
  try {
    const s = await api.sources('enabled')
    sources.value = s.items
  } catch {
    /* 来源列表失败不阻塞收件箱 */
  }
}

watch(
  () => offlineState.active,
  async (active, prev) => {
    if (prev && !active) {
      await load(true)
      void loadSources()
    }
  },
)

onMounted(async () => {
  await load(true)
  void loadSources()
})

function onSearch() {
  cursor.value = null
  load(true)
}
</script>

<template>
  <div class="mx-auto max-w-3xl space-y-3 stagger">
    <header v-if="!offlineMode" class="glass flex flex-wrap items-center gap-2 p-3">
      <input
        v-model="q"
        class="field w-full sm:w-auto sm:flex-1 sm:min-w-[180px]"
        placeholder="搜索消息内容"
        @keyup.enter="onSearch"
      />
      <select v-model="source" class="field min-w-0 flex-1 sm:w-auto sm:flex-none" style="max-width: 180px" @change="onSearch">
        <option value="">全部来源</option>
        <option v-for="s in sources" :key="s.id" :value="s.external_id">
          {{ s.name || s.external_id }}
        </option>
      </select>
      <button class="btn shrink-0" @click="onSearch">查询</button>
    </header>

    <p v-if="offlineMode" class="glass px-4 py-3 text-[13px]" style="color: var(--warn)">
      当前离线，仅展示本地缓存的最近重要消息（共 {{ cachedImportant.length }} 条）
    </p>

    <p v-if="err" class="glass px-4 py-3 text-[13px]" style="color: var(--danger)">{{ err }}</p>

    <template v-if="offlineMode">
      <div v-if="!cachedImportant.length && !loading" class="glass px-6 py-12 text-center">
        <p class="text-sm">暂无本地缓存的重要消息</p>
        <p class="mt-2 text-[12px] muted">恢复网络连接后会自动同步最近 200 条重要消息到本地。</p>
      </div>

      <article
        v-for="m in cachedImportant"
        :key="m.id"
        class="glass glass-hover flex gap-3 px-4 py-3"
      >
        <time class="w-[62px] shrink-0 pt-0.5 text-[11px] sm:w-[78px] leading-4 tabular-nums whitespace-nowrap muted">{{ fmtTime(m.ts) }}</time>
        <div class="min-w-0 flex-1">
          <div class="mb-1 flex flex-wrap items-center gap-x-2 gap-y-1 text-[11px]">
            <span class="badge badge-ok">重要</span>
            <span class="truncate muted">{{ m.group_name || m.group_id }}</span>
            <span v-if="m.sender_name" class="truncate" style="color: var(--fg-mute)">
              {{ m.sender_name }}
            </span>
          </div>
          <p class="text-[13.5px] leading-6 break-words whitespace-pre-wrap">{{ m.summary }}</p>
          <p v-if="m.text && m.text !== m.summary" class="mt-1 text-[12px] leading-5 break-words whitespace-pre-wrap muted">
            {{ m.text }}
          </p>
          <p v-if="m.deadline" class="mt-1 text-[11px]" style="color: var(--warn)">截止 {{ m.deadline }}</p>
        </div>
      </article>
    </template>

    <template v-else>
      <div v-if="!items.length && !loading" class="glass px-6 py-12 text-center">
        <p class="text-sm">还没有消息</p>
        <p class="mt-2 text-[12px] muted">
          在
          <RouterLink to="/admin/sources" class="underline underline-offset-2">
            管理后台 → 来源
          </RouterLink>
          里启用群后，采集端上报的消息才会入库。
        </p>
      </div>

      <article
        v-for="m in items"
        :key="m.id"
        class="glass glass-hover flex gap-3 px-4 py-3"
      >
        <time class="w-[62px] shrink-0 pt-0.5 text-[11px] sm:w-[78px] leading-4 tabular-nums whitespace-nowrap muted">{{ fmtTime(m.ts) }}</time>
        <div class="min-w-0 flex-1">
          <div class="mb-1 flex flex-wrap items-center gap-x-2 gap-y-1 text-[11px]">
            <span class="badge">{{ m.platform === 'qq' ? 'QQ' : '微信' }}</span>
            <span class="truncate muted">{{ m.group_name || m.group_id }}</span>
            <span v-if="m.sender_name" class="truncate" style="color: var(--fg-mute)">
              {{ m.sender_name }}
            </span>
          </div>
          <p class="text-[13.5px] leading-6 break-words whitespace-pre-wrap">{{ m.text }}</p>
        </div>
      </article>

      <div v-if="cursor" class="pb-2 text-center">
        <button class="btn" :disabled="loading" @click="load(false)">
          {{ loading ? '加载中…' : '加载更多' }}
        </button>
      </div>
    </template>
  </div>
</template>
