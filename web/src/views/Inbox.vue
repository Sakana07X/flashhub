<script setup lang="ts">
import { onMounted, ref, watch } from 'vue'
import { RouterLink } from 'vue-router'
import { MessageSquare, RefreshCw, Search as SearchIcon } from 'lucide-vue-next'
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
    <header class="flex items-end justify-between gap-3">
      <div class="min-w-0">
        <h1 class="text-xl font-semibold tracking-tight">消息</h1>
        <p class="text-[12px] muted">
          <template v-if="offlineMode">
            离线快照 · 已缓存 {{ cachedImportant.length }} 条重要消息（只读）
          </template>
          <template v-else>
            已加载 {{ items.length }} 条群聊与私聊消息
          </template>
        </p>
      </div>
      <button
        class="btn min-h-[44px] sm:min-h-[38px] shrink-0"
        type="button"
        :disabled="loading"
        @click="load(true)"
      >
        <RefreshCw
          class="h-4 w-4 shrink-0"
          :class="{ 'animate-spin': loading }"
          aria-hidden="true"
        />
        <span>刷新</span>
      </button>
    </header>

    <div v-if="!offlineMode" role="search" aria-label="搜索消息" class="glass p-3">
      <form class="flex flex-wrap items-center gap-2" @submit.prevent="onSearch">
        <div class="relative min-w-[180px] flex-1">
          <SearchIcon
            class="pointer-events-none absolute top-1/2 left-3 h-4 w-4 -translate-y-1/2 muted"
            aria-hidden="true"
          />
          <input
            v-model="q"
            type="search"
            class="field field-with-icon min-h-[44px] sm:min-h-[38px] pl-10"
            placeholder="搜索消息内容"
            aria-label="搜索消息内容"
            enterkeyhint="search"
          />
        </div>
        <select
          v-model="source"
          class="field min-h-[44px] sm:min-h-[38px] min-w-0 flex-1 sm:w-44 sm:flex-none"
          aria-label="按来源筛选"
          @change="onSearch"
        >
          <option value="">全部来源</option>
          <option v-for="s in sources" :key="s.id" :value="s.external_id">
            {{ s.name || s.external_id }}
          </option>
        </select>
        <button type="submit" class="btn min-h-[44px] sm:min-h-[38px] shrink-0 px-4">查询</button>
      </form>
    </div>

    <p v-if="offlineMode" class="glass px-4 py-3 text-[13px]" style="color: var(--warn)">
      当前离线，仅展示本地缓存的最近重要消息（共 {{ cachedImportant.length }} 条）
    </p>

    <p v-if="err" role="alert" class="glass px-4 py-3 text-[13px]" style="color: var(--danger)">{{ err }}</p>

    <template v-if="offlineMode">
      <div
        v-if="!cachedImportant.length && !loading"
        class="glass flex flex-col items-center px-6 py-12 text-center"
      >
        <div
          class="mb-3 grid h-11 w-11 place-items-center rounded-2xl border border-[var(--line)] bg-[var(--field-bg)]"
        >
          <MessageSquare class="h-5 w-5 muted" aria-hidden="true" />
        </div>
        <p class="text-[14px] font-semibold">暂无本地缓存的重要消息</p>
        <p class="mt-1.5 text-[12px] muted">恢复网络连接后会自动同步最近 200 条重要消息到本地。</p>
      </div>

      <article
        v-for="m in cachedImportant"
        :key="m.id"
        class="glass glass-hover px-4 py-3.5"
      >
        <div class="flex flex-wrap items-center gap-x-2 gap-y-1 text-[12px]">
          <span class="badge badge-ok">重要</span>
          <span class="truncate font-medium">{{ m.group_name || m.group_id }}</span>
          <span v-if="m.sender_name" class="truncate muted">· {{ m.sender_name }}</span>
          <time class="ml-auto text-[11px] tabular-nums whitespace-nowrap muted">{{ fmtTime(m.ts) }}</time>
        </div>
        <p class="mt-2 text-[13.5px] leading-6 break-words whitespace-pre-wrap">{{ m.summary }}</p>
        <p v-if="m.text && m.text !== m.summary" class="mt-1.5 text-[12px] leading-5 break-words whitespace-pre-wrap muted">
          {{ m.text }}
        </p>
        <p v-if="m.deadline" class="mt-1.5 text-[11.5px] font-medium" style="color: var(--warn)">
          截止 {{ m.deadline }}
        </p>
      </article>
    </template>

    <template v-else>
      <div
        v-if="!items.length && !loading"
        class="glass flex flex-col items-center px-6 py-12 text-center"
      >
        <div
          class="mb-3 grid h-11 w-11 place-items-center rounded-2xl border border-[var(--line)] bg-[var(--field-bg)]"
        >
          <MessageSquare class="h-5 w-5 muted" aria-hidden="true" />
        </div>
        <p class="text-[14px] font-semibold">还没有消息</p>
        <p class="mt-1.5 text-[12px] muted">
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
        class="glass glass-hover px-4 py-3.5"
      >
        <div class="flex flex-wrap items-center gap-x-2 gap-y-1 text-[12px]">
          <span class="badge">{{ m.platform === 'qq' ? 'QQ' : '微信' }}</span>
          <span class="truncate font-medium">{{ m.group_name || m.group_id }}</span>
          <span v-if="m.sender_name" class="truncate muted">· {{ m.sender_name }}</span>
          <time class="ml-auto text-[11px] tabular-nums whitespace-nowrap muted">{{ fmtTime(m.ts) }}</time>
        </div>
        <p class="mt-2 text-[13.5px] leading-6 break-words whitespace-pre-wrap">{{ m.text }}</p>
      </article>

      <div v-if="cursor" class="pt-1 pb-2 text-center">
        <button type="button" class="btn min-h-[40px] px-6" :disabled="loading" @click="load(false)">
          {{ loading ? '加载中…' : '加载更多' }}
        </button>
      </div>
    </template>
  </div>
</template>
