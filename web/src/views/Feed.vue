<script setup lang="ts">
import { computed, onMounted, ref, watch } from 'vue'
import { RouterLink } from 'vue-router'
import {
  AlertTriangle,
  BellRing,
  Check,
  CheckCircle2,
  ChevronDown,
  ChevronUp,
  Clock,
  Inbox as InboxIcon,
  RefreshCw,
  RotateCcw,
  Search as SearchIcon,
  Sparkles,
  X,
} from 'lucide-vue-next'
import {
  api,
  fmtTime,
  type ImportantCounts,
  type ImportantRow,
  type SourceRow,
} from '../api'
import {
  isNetworkError,
  loadOfflineSnapshot,
  markOffline,
  markOnline,
  offlineState,
  runWarmOfflineSync,
} from '../offline'

const DEFAULT_CATEGORIES = ['通知', '作业', '考试', '活动', '其他']

type HandledFilter = '0' | 'all' | '1'
type BackfillFeedback =
  | { kind: 'ok' | 'info' | 'warn'; text: string; detail?: string }
  | { kind: 'error'; text: string; code?: string }

const items = ref<ImportantRow[]>([])
const offlineAll = ref<ImportantRow[]>([])
const categories = ref<string[]>([...DEFAULT_CATEGORIES])
const counts = ref<ImportantCounts | null>(null)
const sources = ref<SourceRow[]>([])

const selectedCategory = ref('')
const handledFilter = ref<HandledFilter>('0')
const hasDeadlineOnly = ref(false)
const selectedSource = ref('')
const queryText = ref('')
const cursor = ref<number | null>(null)

const loading = ref(true)
const loadingMore = ref(false)
const offlineMode = ref(false)
const err = ref('')
const togglingIds = ref<Record<number, boolean>>({})
const expandedIds = ref<Record<number, boolean>>({})

const backfillRanges: { hours: number; label: string }[] = [
  { hours: 24, label: '近 24 小时' },
  { hours: 72, label: '近 72 小时' },
  { hours: 168, label: '近 7 天' },
]
const backfillPanelOpen = ref(false)
const backfillHours = ref(72)
const backfilling = ref(false)
const backfillFeedback = ref<BackfillFeedback | null>(null)
let loadSeq = 0

const handledTabs: { value: HandledFilter; label: string }[] = [
  { value: '0', label: '待处理' },
  { value: 'all', label: '全部' },
  { value: '1', label: '已处理' },
]

function isHandled(row: ImportantRow): boolean {
  return Boolean(row.handled)
}

function categoryBadgeClass(cat: string): string {
  switch (cat) {
    case '考试':
      return 'badge badge-danger'
    case '作业':
      return 'badge badge-warn'
    case '通知':
      return 'badge badge-accent'
    case '活动':
      return 'badge badge-alt'
    default:
      return 'badge'
  }
}

const offlineCounts = computed<ImportantCounts>(() => {
  const byCategory: Record<string, number> = {}
  let unhandled = 0
  let withDeadline = 0
  for (const row of offlineAll.value) {
    const handled = isHandled(row)
    if (!handled) {
      unhandled += 1
      const cat = row.category || '其他'
      byCategory[cat] = (byCategory[cat] ?? 0) + 1
    }
    if (row.deadline) withDeadline += 1
  }
  return {
    total: offlineAll.value.length,
    unhandled,
    with_deadline: withDeadline,
    by_category: byCategory,
  }
})

const activeCounts = computed<ImportantCounts | null>(() =>
  offlineMode.value ? offlineCounts.value : counts.value,
)

const displayCategories = computed(() => {
  const set = new Set<string>(categories.value.length ? categories.value : DEFAULT_CATEGORIES)
  if (offlineMode.value) {
    for (const row of offlineAll.value) {
      if (row.category) set.add(row.category)
    }
  } else if (counts.value?.by_category) {
    for (const key of Object.keys(counts.value.by_category)) {
      if (key) set.add(key)
    }
  }
  return Array.from(set)
})

const sourceOptions = computed(() => {
  if (!offlineMode.value) {
    return sources.value.map((s) => ({
      id: s.external_id,
      name: s.name || s.external_id,
    }))
  }
  const map = new Map<string, string>()
  for (const row of offlineAll.value) {
    if (row.group_id && !map.has(row.group_id)) {
      map.set(row.group_id, row.group_name || row.group_id)
    }
  }
  return Array.from(map.entries()).map(([id, name]) => ({ id, name }))
})

const visibleItems = computed(() => {
  if (!offlineMode.value) return items.value
  const q = queryText.value.trim().toLowerCase()
  return offlineAll.value.filter((row) => {
    const handled = isHandled(row)
    if (handledFilter.value === '0' && handled) return false
    if (handledFilter.value === '1' && !handled) return false
    if (selectedCategory.value && (row.category || '其他') !== selectedCategory.value) return false
    if (selectedSource.value && row.group_id !== selectedSource.value) return false
    if (hasDeadlineOnly.value && !row.deadline) return false
    if (q) {
      const hay = `${row.summary} ${row.text} ${row.action ?? ''} ${row.group_name ?? ''} ${row.sender_name ?? ''}`.toLowerCase()
      if (!hay.includes(q)) return false
    }
    return true
  })
})

function categoryCount(cat: string): number {
  const c = activeCounts.value
  if (!c) return 0
  if (!cat) return c.unhandled
  return c.by_category?.[cat] ?? 0
}

function shouldCollapseText(row: ImportantRow): boolean {
  if (!row.text || row.text.trim() === row.summary.trim()) return false
  return row.text.length > 60
}

function toggleExpand(id: number) {
  expandedIds.value = {
    ...expandedIds.value,
    [id]: !expandedIds.value[id],
  }
}

async function applyOfflineFallback() {
  markOffline()
  offlineMode.value = true
  err.value = ''
  cursor.value = null
  const snap = await loadOfflineSnapshot()
  offlineAll.value = snap?.important ?? []
}

async function load(reset = true) {
  if (!reset && (loadingMore.value || !cursor.value)) return
  const seq = ++loadSeq
  if (reset) {
    loading.value = true
    loadingMore.value = false
    cursor.value = null
  } else {
    loadingMore.value = true
  }
  err.value = ''

  if (offlineState.active) {
    await applyOfflineFallback()
    if (seq === loadSeq) {
      loading.value = false
      loadingMore.value = false
    }
    return
  }

  try {
    const res = await api.important({
      category: selectedCategory.value || undefined,
      source: selectedSource.value || undefined,
      q: queryText.value.trim() || undefined,
      handled: handledFilter.value,
      has_deadline: hasDeadlineOnly.value || undefined,
      before: reset ? undefined : cursor.value ?? undefined,
      limit: 30,
    })
    if (seq !== loadSeq) return
    offlineMode.value = false
    markOnline()
    if (Array.isArray(res.categories) && res.categories.length > 0) {
      categories.value = res.categories
    }
    if (res.counts) {
      counts.value = res.counts
    }
    items.value = reset ? res.items : [...items.value, ...res.items]
    cursor.value = res.next_before ?? null

    if (reset) {
      runWarmOfflineSync(() => Promise.allSettled([api.important(200), api.pushes(200)]))
    }
  } catch (e: any) {
    if (seq !== loadSeq) return
    if (isNetworkError(e)) {
      await applyOfflineFallback()
    } else {
      err.value = e?.message || '加载重要信息流失败'
    }
  } finally {
    if (seq === loadSeq) {
      loading.value = false
      loadingMore.value = false
    }
  }
}

async function loadSources() {
  if (offlineMode.value || offlineState.active) return
  try {
    const res = await api.sources('enabled')
    sources.value = res.items || []
  } catch {
    /* 来源列表失败不阻塞阅读端 */
  }
}

function selectCategory(cat: string, ev?: MouseEvent) {
  if (selectedCategory.value === cat) return
  selectedCategory.value = cat
  const el = ev?.currentTarget as HTMLElement | null
  el?.scrollIntoView({ block: 'nearest', inline: 'nearest', behavior: 'smooth' })
  if (!offlineMode.value) {
    void load(true)
  }
}

function selectHandled(next: HandledFilter) {
  if (handledFilter.value === next) return
  handledFilter.value = next
  if (!offlineMode.value) {
    void load(true)
  }
}

function onFilterChange() {
  if (!offlineMode.value) {
    void load(true)
  }
}

async function runBackfill(overrideHours?: number) {
  if (backfilling.value || offlineMode.value || offlineState.active) return
  const hours = overrideHours ?? backfillHours.value
  backfilling.value = true
  backfillFeedback.value = null
  try {
    const res = await api.backfillImportant({ hours, limit: 100 })
    if (res.failed_batches > 0) {
      const parts = [
        `检查 ${res.scanned} 条未判定消息`,
        `成功判定 ${res.judged_batches} 批`,
        `失败 ${res.failed_batches} 批`,
      ]
      if (res.important_created > 0) {
        parts.push(`新增 ${res.important_created} 条重要消息`)
      }
      const suffix = res.truncated ? '（仍有更早批次，可再次扫描）' : ''
      backfillFeedback.value = {
        kind: 'warn',
        text: `扫描完成（部分批次失败）：${parts.join('，')}${suffix}`,
        detail: res.last_error || undefined,
      }
      if (res.important_created > 0) {
        await load(true)
      }
    } else if (res.important_created > 0) {
      const suffix = res.truncated ? '（仍有更早批次，可再次扫描）' : ''
      backfillFeedback.value = {
        kind: 'ok',
        text: `扫描完成：检查 ${res.scanned} 条未判定消息，新增 ${res.important_created} 条重要消息${suffix}`,
      }
      backfillPanelOpen.value = false
      await load(true)
    } else if (res.scanned === 0) {
      backfillFeedback.value = {
        kind: 'info',
        text: `近 ${res.hours} 小时内暂无未判定的已启用群消息`,
      }
    } else {
      const suffix = res.truncated ? '（仍有更早批次，可再次扫描）' : ''
      backfillFeedback.value = {
        kind: 'info',
        text: `已扫描近 ${res.hours} 小时共 ${res.scanned} 条消息（初筛过滤 ${res.filtered_out} 条，LLM 判定 ${res.judged_batches} 批），暂未发现新的重要消息${suffix}`,
      }
    }
  } catch (e: any) {
    if (isNetworkError(e)) {
      await applyOfflineFallback()
    } else {
      backfillFeedback.value = {
        kind: 'error',
        text: e?.message || '扫描补判失败',
        code: typeof e?.code === 'string' ? e.code : undefined,
      }
    }
  } finally {
    backfilling.value = false
  }
}

async function toggleHandled(row: ImportantRow) {
  if (offlineMode.value || offlineState.active || togglingIds.value[row.id]) return
  const prevHandled = isHandled(row)
  const prevHandledAt = row.handled_at ?? null
  const nextHandled = !prevHandled
  const cat = row.category || '其他'

  togglingIds.value = { ...togglingIds.value, [row.id]: true }
  row.handled = nextHandled
  row.handled_at = nextHandled ? Date.now() : null

  if (counts.value) {
    const delta = nextHandled ? -1 : 1
    counts.value = {
      ...counts.value,
      unhandled: Math.max(0, counts.value.unhandled + delta),
      by_category: {
        ...counts.value.by_category,
        [cat]: Math.max(0, (counts.value.by_category[cat] ?? 0) + delta),
      },
    }
  }

  try {
    const res = await api.setImportantHandled(row.id, nextHandled)
    row.handled = res.handled
    row.handled_at = res.handled_at
    if (
      (handledFilter.value === '0' && res.handled) ||
      (handledFilter.value === '1' && !res.handled)
    ) {
      items.value = items.value.filter((item) => item.id !== row.id)
    }
  } catch (e: any) {
    // 失败回滚乐观更新
    row.handled = prevHandled
    row.handled_at = prevHandledAt
    if (counts.value) {
      const revertDelta = nextHandled ? 1 : -1
      counts.value = {
        ...counts.value,
        unhandled: Math.max(0, counts.value.unhandled + revertDelta),
        by_category: {
          ...counts.value.by_category,
          [cat]: Math.max(0, (counts.value.by_category[cat] ?? 0) + revertDelta),
        },
      }
    }
    if (isNetworkError(e)) {
      await applyOfflineFallback()
    } else {
      err.value = e?.message || '更新处理状态失败'
    }
  } finally {
    const copy = { ...togglingIds.value }
    delete copy[row.id]
    togglingIds.value = copy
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
</script>

<template>
  <div class="mx-auto max-w-3xl space-y-3 stagger">
    <header class="flex flex-wrap items-end justify-between gap-3">
      <div class="min-w-0">
        <h1 class="text-xl font-semibold tracking-tight">分类信息流</h1>
        <p class="text-[12px] muted">
          <template v-if="offlineMode">
            离线快照 · 共 {{ offlineAll.length }} 条重要消息（只读）
          </template>
          <template v-else-if="activeCounts">
            待处理 {{ activeCounts.unhandled }} 条 · 含截止 {{ activeCounts.with_deadline }} 条
          </template>
          <template v-else>
            智能筛选后的重要群消息与待办事项
          </template>
        </p>
      </div>
      <div class="flex shrink-0 flex-wrap items-center gap-2">
        <button
          v-if="!offlineMode"
          class="btn min-h-[44px] sm:min-h-[38px] shrink-0"
          type="button"
          aria-controls="feed-backfill-panel"
          :aria-expanded="backfillPanelOpen"
          :disabled="backfilling"
          @click="backfillPanelOpen = !backfillPanelOpen"
        >
          <RefreshCw
            v-if="backfilling"
            class="h-4 w-4 shrink-0 animate-spin"
            aria-hidden="true"
          />
          <Sparkles v-else class="h-4 w-4 shrink-0" aria-hidden="true" />
          <span>{{ backfilling ? '扫描中…' : '扫描补判' }}</span>
        </button>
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
      </div>
    </header>

    <!-- 扫描补判轻量选项栏 -->
    <section
      v-if="!offlineMode && backfillPanelOpen"
      id="feed-backfill-panel"
      class="glass flex flex-wrap items-center justify-between gap-2.5 px-3.5 py-2.5"
      aria-label="历史消息回溯扫描选项"
    >
      <div class="flex min-w-0 flex-1 flex-wrap items-center gap-2">
        <span class="text-[12px] font-medium muted">扫描范围</span>
        <div
          class="seg-control w-full sm:w-auto sm:min-w-[260px]"
          role="group"
          aria-label="选择扫描时间范围"
        >
          <button
            v-for="r in backfillRanges"
            :key="r.hours"
            type="button"
            class="seg-btn"
            :aria-pressed="backfillHours === r.hours"
            :disabled="backfilling"
            @click="backfillHours = r.hours"
          >
            {{ r.label }}
          </button>
        </div>
      </div>
      <div class="flex shrink-0 items-center gap-2">
        <button
          type="button"
          class="btn btn-primary min-h-[40px] sm:min-h-[36px] shrink-0 px-3.5"
          :disabled="backfilling"
          @click="runBackfill()"
        >
          <RefreshCw
            v-if="backfilling"
            class="h-3.5 w-3.5 shrink-0 animate-spin"
            aria-hidden="true"
          />
          <Sparkles v-else class="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
          <span>{{ backfilling ? '正在扫描判定…' : '开始扫描' }}</span>
        </button>
      </div>
    </section>

    <!-- 顶部横向可滚动分类筛选条 -->
    <div
      class="chip-scroller"
      role="group"
      aria-label="按分类筛选"
    >
      <button
        type="button"
        class="chip"
        :aria-pressed="selectedCategory === ''"
        @click="selectCategory('', $event)"
      >
        <span>全部</span>
        <span v-if="activeCounts" class="chip-count tabular-nums">{{ categoryCount('') }}</span>
      </button>
      <button
        v-for="cat in displayCategories"
        :key="cat"
        type="button"
        class="chip"
        :aria-pressed="selectedCategory === cat"
        @click="selectCategory(cat, $event)"
      >
        <span>{{ cat }}</span>
        <span
          v-if="activeCounts && categoryCount(cat) > 0"
          class="chip-count tabular-nums"
        >
          {{ categoryCount(cat) }}
        </span>
      </button>
    </div>

    <!-- 筛选栏 -->
    <div role="search" aria-label="筛选重要消息" class="glass space-y-2.5 p-3">
      <form class="space-y-2.5" @submit.prevent="onFilterChange">
        <div class="flex flex-wrap items-center gap-2">
          <div
            class="seg-control min-w-[204px] flex-1 sm:flex-none sm:w-[228px]"
            role="group"
            aria-label="处理状态筛选"
          >
            <button
              v-for="t in handledTabs"
              :key="t.value"
              type="button"
              class="seg-btn"
              :aria-pressed="handledFilter === t.value"
              @click="selectHandled(t.value)"
            >
              {{ t.label }}
            </button>
          </div>

          <button
            type="button"
            class="inline-flex min-h-[44px] sm:min-h-[38px] cursor-pointer items-center gap-1.5 rounded-[10px] border px-3 text-[12.5px] font-medium transition-colors select-none"
            :class="
              hasDeadlineOnly
                ? 'border-[var(--accent)] bg-[var(--accent-soft)] text-[var(--fg)]'
                : 'border-[var(--field-border)] bg-[var(--field-bg)] text-[var(--fg-dim)] hover:border-[var(--line-strong)] hover:text-[var(--fg)]'
            "
            :aria-pressed="hasDeadlineOnly"
            @click="
              hasDeadlineOnly = !hasDeadlineOnly;
              onFilterChange()
            "
          >
            <Clock class="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
            <span>仅看有截止</span>
          </button>
        </div>

        <div class="flex flex-wrap items-center gap-2">
          <div class="relative min-w-[180px] flex-1">
            <SearchIcon
              class="pointer-events-none absolute top-1/2 left-3 h-4 w-4 -translate-y-1/2 muted"
              aria-hidden="true"
            />
            <input
              v-model="queryText"
              type="search"
              class="field field-with-icon min-h-[44px] sm:min-h-[38px] pl-10"
              placeholder="搜索摘要、建议动作或原文"
              aria-label="搜索重要消息"
              enterkeyhint="search"
            />
          </div>

          <select
            v-model="selectedSource"
            class="field min-h-[44px] sm:min-h-[38px] min-w-0 flex-1 sm:w-44 sm:flex-none"
            aria-label="按来源筛选"
            @change="onFilterChange"
          >
            <option value="">全部来源</option>
            <option v-for="s in sourceOptions" :key="s.id" :value="s.id">
              {{ s.name }}
            </option>
          </select>

          <button type="submit" class="btn min-h-[44px] sm:min-h-[38px] shrink-0 px-4">筛选</button>
        </div>
      </form>
    </div>

    <div
      v-if="backfillFeedback"
      :role="backfillFeedback.kind === 'error' || backfillFeedback.kind === 'warn' ? 'alert' : 'status'"
      :aria-live="backfillFeedback.kind === 'error' || backfillFeedback.kind === 'warn' ? 'assertive' : 'polite'"
      class="glass flex flex-wrap items-start justify-between gap-2.5 px-4 py-3 text-[13px]"
      :style="
        backfillFeedback.kind === 'ok'
          ? 'border-color: var(--ok-line); background: var(--ok-bg)'
          : backfillFeedback.kind === 'warn'
            ? 'border-color: var(--warn-line); background: var(--warn-bg)'
            : backfillFeedback.kind === 'error'
              ? 'border-color: var(--danger-line); background: var(--danger-bg)'
              : ''
      "
    >
      <div class="flex min-w-0 flex-1 items-start gap-2">
        <CheckCircle2
          v-if="backfillFeedback.kind === 'ok'"
          class="mt-0.5 h-4 w-4 shrink-0"
          style="color: var(--ok)"
          aria-hidden="true"
        />
        <AlertTriangle
          v-else-if="backfillFeedback.kind === 'warn' || backfillFeedback.kind === 'error'"
          class="mt-0.5 h-4 w-4 shrink-0"
          :style="{ color: backfillFeedback.kind === 'error' ? 'var(--danger)' : 'var(--warn)' }"
          aria-hidden="true"
        />
        <Sparkles
          v-else
          class="mt-0.5 h-4 w-4 shrink-0"
          style="color: var(--accent)"
          aria-hidden="true"
        />
        <div class="min-w-0 flex-1 space-y-1">
          <p
            class="leading-5 font-medium break-words"
            :style="
              backfillFeedback.kind === 'ok'
                ? 'color: var(--ok)'
                : backfillFeedback.kind === 'warn'
                  ? 'color: var(--warn)'
                  : backfillFeedback.kind === 'error'
                    ? 'color: var(--danger)'
                    : ''
            "
          >
            {{ backfillFeedback.text }}
          </p>
          <p
            v-if="'detail' in backfillFeedback && backfillFeedback.detail"
            class="break-all font-mono text-[11.5px] leading-5 muted"
          >
            {{ backfillFeedback.detail }}
          </p>
        </div>
      </div>
      <div class="flex shrink-0 items-center gap-2">
        <RouterLink
          v-if="backfillFeedback.kind === 'error' && backfillFeedback.code === 'LLM_NOT_CONFIGURED'"
          to="/admin/settings?tab=model"
          class="btn btn-primary min-h-[36px] shrink-0 px-3 text-[12px]"
        >
          前往配置模型
        </RouterLink>
        <button
          type="button"
          class="inline-flex h-8 w-8 shrink-0 cursor-pointer items-center justify-center rounded-lg hover:bg-[var(--glass-bg-hover)]"
          aria-label="关闭提示"
          @click="backfillFeedback = null"
        >
          <X class="h-4 w-4 muted" aria-hidden="true" />
        </button>
      </div>
    </div>

    <p v-if="err" role="alert" class="glass px-4 py-3 text-[13px]" style="color: var(--danger)">
      {{ err }}
    </p>

    <div v-if="loading && !visibleItems.length" class="glass px-6 py-12 text-center text-[13px] muted">
      加载中…
    </div>

    <div v-else-if="!visibleItems.length" class="glass flex flex-col items-center px-6 py-12 text-center">
      <div
        class="mb-3 grid h-11 w-11 place-items-center rounded-2xl border border-[var(--line)] bg-[var(--field-bg)]"
      >
        <InboxIcon class="h-5 w-5 muted" aria-hidden="true" />
      </div>
      <p class="text-[14px] font-semibold">
        {{
          offlineMode
            ? '当前筛选条件下没有缓存的重要消息'
            : handledFilter === '0'
              ? '当前没有待处理的重要消息'
              : '暂无符合条件的重要消息'
        }}
      </p>
      <p class="mt-1.5 max-w-md text-[12px] leading-5 muted">
        {{
          offlineMode
            ? '可切换分类或清空关键词查看其他本地缓存记录。'
            : '被智能判定为重要的群消息会自动归类到这里，并提取建议动作与截止时间。'
        }}
      </p>
      <button
        v-if="!offlineMode"
        type="button"
        class="btn btn-primary mt-4 min-h-[44px] px-4"
        :disabled="backfilling"
        @click="runBackfill(72)"
      >
        <RefreshCw
          v-if="backfilling"
          class="h-4 w-4 shrink-0 animate-spin"
          aria-hidden="true"
        />
        <Sparkles v-else class="h-4 w-4 shrink-0" aria-hidden="true" />
        <span>{{ backfilling ? '正在扫描判定…' : '扫描最近 72 小时消息' }}</span>
      </button>
    </div>

    <div v-else class="space-y-3">
      <article
        v-for="row in visibleItems"
        :key="row.id"
        class="glass glass-hover px-4 py-3.5"
        :class="{ 'opacity-75': isHandled(row) }"
      >
        <!-- 顶部元信息 -->
        <div class="flex flex-wrap items-center gap-2 text-[12px]">
          <span :class="categoryBadgeClass(row.category || '其他')">
            {{ row.category || '其他' }}
          </span>
          <span class="truncate font-medium">{{ row.group_name || row.group_id }}</span>
          <span v-if="row.sender_name" class="truncate muted">· {{ row.sender_name }}</span>
          <span
            v-if="row.notified"
            class="badge badge-ok inline-flex items-center gap-1"
            title="已触发推送通知"
          >
            <BellRing class="h-3 w-3 shrink-0" aria-hidden="true" />
            <span>已推送</span>
          </span>
          <span v-if="isHandled(row)" class="badge">已处理</span>
          <span class="ml-auto flex items-center gap-2 text-[11px] tabular-nums muted">
            <span v-if="typeof row.score === 'number'" title="重要度分值">
              {{ Math.round(row.score * 100) }}%
            </span>
            <time>{{ fmtTime(row.ts || row.created_at) }}</time>
          </span>
        </div>

        <!-- 主体摘要 -->
        <p class="mt-2.5 text-[14.5px] leading-6 font-semibold break-words">
          {{ row.summary }}
        </p>

        <!-- 建议动作 -->
        <div
          v-if="row.action"
          class="mt-2.5 flex items-start gap-2 rounded-xl border border-[var(--line)] bg-[var(--accent-soft)] px-3 py-2 text-[13px]"
        >
          <Sparkles
            class="mt-0.5 h-4 w-4 shrink-0"
            style="color: var(--accent)"
            aria-hidden="true"
          />
          <div class="min-w-0 flex-1">
            <span class="font-medium" style="color: var(--accent)">建议动作：</span>
            <span class="break-words">{{ row.action }}</span>
          </div>
        </div>

        <!-- 截止时间 -->
        <div
          v-if="row.deadline"
          class="mt-2 inline-flex items-center gap-1.5 rounded-lg border px-2.5 py-1 text-[12px] font-medium"
          style="color: var(--warn); border-color: var(--warn-line); background: var(--warn-bg)"
        >
          <Clock class="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
          <span>截止：{{ row.deadline }}</span>
        </div>

        <!-- 原始群消息：短文直显，长文默认折叠 -->
        <div v-if="row.text && row.text.trim() !== row.summary.trim()" class="mt-2.5">
          <template v-if="!shouldCollapseText(row)">
            <p class="rounded-xl border border-[var(--line)] bg-[var(--field-bg)] px-3 py-2 text-[12.5px] leading-5 break-words whitespace-pre-wrap muted">
              {{ row.text }}
            </p>
          </template>
          <template v-else>
            <button
              type="button"
              class="inline-flex min-h-[36px] items-center gap-1 text-[12px] font-medium muted hover:text-[var(--fg)]"
              :aria-expanded="Boolean(expandedIds[row.id])"
              @click="toggleExpand(row.id)"
            >
              <ChevronUp v-if="expandedIds[row.id]" class="h-4 w-4 shrink-0" aria-hidden="true" />
              <ChevronDown v-else class="h-4 w-4 shrink-0" aria-hidden="true" />
              <span>{{ expandedIds[row.id] ? '收起原始消息' : '展开原始消息' }}</span>
            </button>
            <p
              v-if="expandedIds[row.id]"
              class="mt-1.5 rounded-xl border border-[var(--line)] bg-[var(--field-bg)] px-3 py-2.5 text-[12.5px] leading-5 break-words whitespace-pre-wrap dim"
            >
              {{ row.text }}
            </p>
          </template>
        </div>

        <!-- 操作区 -->
        <div class="mt-3 flex flex-wrap items-center justify-between gap-2 border-t border-[var(--line)] pt-2.5">
          <span v-if="row.handled_at" class="text-[11px] muted">
            处理于 {{ fmtTime(row.handled_at) }}
          </span>
          <span v-else class="text-[11px] muted">
            {{ offlineMode ? '离线只读模式' : '点击右侧按钮归档待办' }}
          </span>
          <button
            type="button"
            class="btn min-h-[44px] px-4"
            :class="isHandled(row) ? '' : 'btn-primary'"
            :disabled="offlineMode || offlineState.active || Boolean(togglingIds[row.id])"
            @click="toggleHandled(row)"
          >
            <RotateCcw v-if="isHandled(row)" class="h-4 w-4 shrink-0" aria-hidden="true" />
            <Check v-else class="h-4 w-4 shrink-0" aria-hidden="true" />
            <span>
              {{
                togglingIds[row.id]
                  ? '更新中…'
                  : isHandled(row)
                    ? '恢复待办'
                    : '标记已处理'
              }}
            </span>
          </button>
        </div>
      </article>

      <div v-if="!offlineMode && cursor" class="pt-1 pb-2 text-center">
        <button
          type="button"
          class="btn min-h-[44px] px-6"
          :disabled="loadingMore"
          @click="load(false)"
        >
          {{ loadingMore ? '加载中…' : '加载更多' }}
        </button>
      </div>
    </div>
  </div>
</template>
