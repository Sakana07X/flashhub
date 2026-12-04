<script setup lang="ts">
import { computed, onMounted, ref } from 'vue'
import { api, fmtTime, type SourceRow } from '../api'

const items = ref<SourceRow[]>([])
const loading = ref(true)
const err = ref('')
const acting = ref<number | null>(null)

const groups = computed(() => ({
  pending: items.value.filter((s) => s.status === 'pending'),
  enabled: items.value.filter((s) => s.status === 'enabled'),
  ignored: items.value.filter((s) => s.status === 'ignored'),
}))

async function load() {
  loading.value = true
  err.value = ''
  try {
    const res = await api.sources()
    items.value = res.items
  } catch (e: any) {
    err.value = e?.message || '加载失败'
  } finally {
    loading.value = false
  }
}

async function setStatus(s: SourceRow, status: string) {
  acting.value = s.id
  try {
    await api.setSource(s.id, status)
    s.status = status as any
  } catch (e: any) {
    err.value = e?.message || '操作失败'
  } finally {
    acting.value = null
  }
}

onMounted(load)
</script>

<template>
  <div class="mx-auto max-w-3xl space-y-4 stagger">
    <header class="flex items-end justify-between gap-3">
      <div>
        <h1 class="text-xl font-semibold tracking-tight">来源</h1>
        <p class="text-[12px] muted">新群默认待确认，启用后才入库与参与筛选</p>
      </div>
      <button class="btn" :disabled="loading" @click="load">刷新</button>
    </header>

    <p v-if="err" class="glass px-4 py-3 text-[13px]" style="color: #ff7b7b">{{ err }}</p>

    <section v-if="groups.pending.length" class="space-y-2">
      <h2 class="px-1 text-[12px] font-medium" style="color: #fbbf24">
        待确认 · {{ groups.pending.length }}
      </h2>
      <article
        v-for="s in groups.pending"
        :key="s.id"
        class="glass px-4 py-3"
        style="border-color: rgba(251, 191, 36, 0.28)"
      >
        <div class="flex flex-wrap items-center gap-2">
          <span class="badge">{{ s.platform === 'qq' ? 'QQ' : '微信' }}</span>
          <span class="text-sm font-medium">{{ s.name || s.external_id }}</span>
          <span class="badge">{{ s.scope === 'group' ? '群' : '私聊' }}</span>
          <span class="ml-auto text-[11px] muted">{{ fmtTime(s.last_seen_at) }}</span>
        </div>
        <p v-if="s.preview" class="mt-2 text-[12.5px] muted line-clamp-2">{{ s.preview }}</p>
        <div class="mt-3 flex items-center gap-2">
          <button class="btn btn-primary" :disabled="acting === s.id" @click="setStatus(s, 'enabled')">
            启用
          </button>
          <button class="btn" :disabled="acting === s.id" @click="setStatus(s, 'ignored')">
            忽略
          </button>
          <span class="ml-auto text-[11px] muted">{{ s.message_count }} 条预览</span>
        </div>
      </article>
    </section>

    <section class="space-y-2">
      <h2 class="px-1 text-[12px] font-medium muted">已启用 · {{ groups.enabled.length }}</h2>
      <div v-if="!groups.enabled.length && !loading" class="glass px-4 py-6 text-center text-[12px] muted">
        还没有启用的来源
      </div>
      <article
        v-for="s in groups.enabled"
        :key="s.id"
        class="glass glass-hover flex items-center gap-3 px-4 py-3"
      >
        <span class="badge badge-ok">启用</span>
        <div class="min-w-0 flex-1">
          <div class="truncate text-sm">{{ s.name || s.external_id }}</div>
          <div class="truncate text-[11px] muted">
            {{ s.platform }} · {{ s.scope }} · {{ s.external_id }}
          </div>
        </div>
        <button class="btn" :disabled="acting === s.id" @click="setStatus(s, 'ignored')">停用</button>
      </article>
    </section>

    <section v-if="groups.ignored.length" class="space-y-2">
      <h2 class="px-1 text-[12px] font-medium muted">已忽略 · {{ groups.ignored.length }}</h2>
      <article
        v-for="s in groups.ignored"
        :key="s.id"
        class="glass-soft flex items-center gap-3 px-4 py-2.5 opacity-70"
      >
        <span class="badge">忽略</span>
        <div class="min-w-0 flex-1 truncate text-[13px]">{{ s.name || s.external_id }}</div>
        <button class="btn" :disabled="acting === s.id" @click="setStatus(s, 'enabled')">恢复</button>
      </article>
    </section>
  </div>
</template>
