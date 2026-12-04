<script setup lang="ts">
import { onMounted, ref } from 'vue'
import { api, fmtTime, type MessageRow, type SourceRow } from '../api'

const items = ref<MessageRow[]>([])
const sources = ref<SourceRow[]>([])
const q = ref('')
const source = ref('')
const cursor = ref<number | null>(null)
const loading = ref(false)
const err = ref('')

async function load(reset = false) {
  if (loading.value) return
  loading.value = true
  err.value = ''
  try {
    const res = await api.messages({
      q: q.value.trim(),
      source: source.value,
      before: reset ? undefined : cursor.value || undefined,
      limit: 30,
    })
    items.value = reset ? res.items : [...items.value, ...res.items]
    cursor.value = res.next_before
  } catch (e: any) {
    err.value = e?.message || '加载失败'
  } finally {
    loading.value = false
  }
}

onMounted(async () => {
  await load(true)
  try {
    const s = await api.sources('enabled')
    sources.value = s.items
  } catch {
    /* 来源列表失败不阻塞收件箱 */
  }
})

function onSearch() {
  cursor.value = null
  load(true)
}
</script>

<template>
  <div class="mx-auto max-w-3xl space-y-3 stagger">
    <header class="glass flex flex-wrap items-center gap-2 p-3">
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

    <p v-if="err" class="glass px-4 py-3 text-[13px]" style="color: var(--danger)">{{ err }}</p>

    <div v-if="!items.length && !loading" class="glass px-6 py-12 text-center">
      <p class="text-sm">还没有消息</p>
      <p class="mt-2 text-[12px] muted">
        在「来源」里启用群后，采集端上报的消息才会入库。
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
  </div>
</template>
