<script setup lang="ts">
import { computed, onMounted, ref, watch } from 'vue'
import { RouterLink } from 'vue-router'
import { AlertTriangle, ArrowRight, Radio, RefreshCw } from 'lucide-vue-next'
import {
  api,
  fmtTime,
  type CollectorRow,
  type ImportantRow,
  type OneBotOnlineInstance,
  type ServerUpdateStatus,
  type SourceRow,
  type StatusResp,
} from '../api'
import CountUp from '../components/CountUp.vue'
import {
  isNetworkError,
  loadOfflineSnapshot,
  markOffline,
  markOnline,
  offlineState,
  runWarmOfflineSync,
} from '../offline'

const st = ref<StatusResp | null>(null)
const serverUpdate = ref<ServerUpdateStatus | null>(null)
const collectors = ref<CollectorRow[]>([])
const important = ref<ImportantRow[]>([])
const pending = ref<SourceRow[]>([])
const cachedPushCount = ref(0)
const offlineMode = ref(false)
const loading = ref(true)
const err = ref('')

interface KpiTile {
  label: string
  value: number
  hint: string
  accent?: string
  to?: string
}

const tiles = computed<KpiTile[]>(() => {
  if (offlineMode.value) {
    return [
      { label: '缓存重要', value: important.value.length, hint: '本地快照', accent: 'var(--accent)' },
      { label: '缓存推送', value: cachedPushCount.value, hint: '本地快照' },
      { label: '消息', value: 0, hint: '离线不可用' },
      { label: '待确认', value: 0, hint: '离线不可用' },
    ]
  }
  const s = st.value
  const pendingSources = s?.pending_sources ?? 0
  return [
    { label: '消息', value: s?.messages ?? 0, hint: '已入库' },
    { label: '重要', value: s?.important ?? 0, hint: '判定命中', accent: 'var(--accent)' },
    { label: '待推送', value: s?.pending_push ?? 0, hint: '队列中', accent: (s?.pending_push ?? 0) > 0 ? 'var(--accent-alt)' : undefined },
    {
      label: '待确认',
      value: pendingSources,
      hint: pendingSources > 0 ? '点击前往处理' : '新来源',
      accent: pendingSources > 0 ? 'var(--warn)' : undefined,
      to: pendingSources > 0 ? '/admin/sources' : undefined,
    },
  ]
})

const hasLlmDiag = computed(() => {
  const llm = st.value?.llm
  if (!llm) return false
  return Boolean((llm.last_error && llm.last_error.trim()) || llm.failed > 0)
})

const onebotInstances = computed<OneBotOnlineInstance[]>(() => st.value?.onebot?.instances ?? [])

const legacyOnebotEntries = computed(() => {
  if (onebotInstances.value.length > 0) return []
  const ob = st.value?.onebot
  if (!ob) return []
  const out: Array<{ key: string; label: string; value: string; connected: boolean }> = []
  const isConnected = (raw?: string) => {
    if (typeof raw !== 'string' || !raw) return false
    const status = raw.toLowerCase()
    return status === 'online' || status === 'connected'
  }
  if (typeof ob.small === 'string' && isConnected(ob.small)) {
    out.push({
      key: 'small',
      label: '通道 small',
      value: ob.small,
      connected: true,
    })
  }
  if (typeof ob.big === 'string' && isConnected(ob.big)) {
    out.push({
      key: 'big',
      label: '通道 big',
      value: ob.big,
      connected: true,
    })
  }
  return out
})

function onebotModeLabel(mode: OneBotOnlineInstance['mode'] | string): string {
  switch (mode) {
    case 'receive_only':
      return '只收不发 · 严格只读'
    case 'bidirectional':
      return '可收可发'
    case 'send_only':
      return '只发不收'
    default:
      return mode || '未知模式'
  }
}

function onebotModeBadge(mode: OneBotOnlineInstance['mode'] | string): string {
  switch (mode) {
    case 'receive_only':
      return 'badge badge-ok'
    case 'bidirectional':
      return 'badge badge-accent'
    case 'send_only':
      return 'badge badge-alt'
    default:
      return 'badge'
  }
}

const pipeline = computed(() => {
  const s = st.value
  if (!s) return []
  return [
    { k: '规则通过', v: s.filter?.passed ?? 0 },
    { k: '规则拒绝', v: s.filter?.rejected ?? 0 },
    { k: 'LLM 判定', v: s.llm?.judged ?? 0 },
    { k: 'LLM 重要', v: s.llm?.important ?? 0 },
    { k: 'LLM 失败', v: s.llm?.failed ?? 0 },
    { k: '规则条数', v: s.rules ?? 0 },
    { k: '聚合窗口', v: s.aggregate?.pending_windows ?? 0 },
    { k: '聚合批次', v: s.aggregate?.batches ?? 0 },
  ]
})

async function applyOfflineFallback() {
  markOffline()
  offlineMode.value = true
  err.value = ''
  st.value = null
  collectors.value = []
  pending.value = []
  const snap = await loadOfflineSnapshot()
  important.value = snap?.important ?? []
  cachedPushCount.value = snap?.pushes.length ?? 0
}

async function load() {
  loading.value = true
  err.value = ''
  if (offlineState.active) {
    await applyOfflineFallback()
    loading.value = false
    return
  }

  const [a, b, c, d, u] = await Promise.allSettled([
    api.status(),
    api.important(6),
    api.sources('pending'),
    api.collectors(),
    api.serverUpdateStatus(),
  ])
  const netFailed =
    (a.status === 'rejected' && isNetworkError(a.reason)) ||
    (b.status === 'rejected' && isNetworkError(b.reason))

  if (netFailed) {
    await applyOfflineFallback()
    loading.value = false
    return
  }

  offlineMode.value = false
  markOnline()
  if (a.status === 'fulfilled') {
    st.value = a.value
    collectors.value = a.value.collectors ?? []
  } else {
    err.value = a.reason?.message || '状态读取失败'
  }
  if (d.status === 'fulfilled' && Array.isArray(d.value.items) && d.value.items.length > 0) {
    collectors.value = d.value.items
  }
  if (b.status === 'fulfilled') important.value = b.value.items
  if (c.status === 'fulfilled') pending.value = c.value.items
  if (u.status === 'fulfilled') serverUpdate.value = u.value
  loading.value = false

  if (a.status === 'fulfilled' || b.status === 'fulfilled') {
    runWarmOfflineSync(() => Promise.allSettled([api.important(200), api.pushes(200)]))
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

onMounted(load)
</script>

<template>
  <div class="mx-auto max-w-4xl space-y-4">
    <header class="flex items-end justify-between gap-3">
      <div class="min-w-0">
        <div class="flex flex-wrap items-center gap-2">
          <h1 class="text-xl font-semibold tracking-tight">概览</h1>
          <RouterLink
            v-if="!offlineMode && serverUpdate?.available && serverUpdate?.latest_version"
            to="/admin/settings"
            class="badge badge-ok font-mono transition-opacity hover:opacity-85"
          >
            新版本 v{{ serverUpdate.latest_version }} →
          </RouterLink>
        </div>
        <p class="text-[12px] muted">
          {{
            offlineMode
              ? `离线只读 · 已缓存 ${important.length} 条重要消息、${cachedPushCount} 条推送`
              : st
                ? `v${st.version} · ${st.llm?.enabled ? 'LLM 已启用' : 'LLM 未配置'}`
                : '读取中'
          }}
        </p>
      </div>
      <button class="btn min-h-[38px] shrink-0" type="button" :disabled="loading" @click="load">
        <RefreshCw class="h-4 w-4 shrink-0" :class="{ 'animate-spin': loading }" aria-hidden="true" />
        <span>{{ loading ? '刷新中…' : '刷新' }}</span>
      </button>
    </header>

    <p v-if="err" role="alert" class="glass px-4 py-3 text-[13px]" style="color: var(--danger)">{{ err }}</p>

    <section class="stagger grid grid-cols-2 gap-3 md:grid-cols-4">
      <component
        :is="t.to ? RouterLink : 'article'"
        v-for="t in tiles"
        :key="t.label"
        :to="t.to"
        class="glass lift block px-4 py-3.5"
        :class="t.to ? 'glass-hover cursor-pointer' : ''"
      >
        <div class="flex items-center justify-between gap-1.5">
          <p class="text-[11.5px] font-medium muted">{{ t.label }}</p>
          <ArrowRight v-if="t.to" class="h-3.5 w-3.5 shrink-0" :style="{ color: t.accent || 'var(--fg-mute)' }" aria-hidden="true" />
        </div>
        <p
          class="mt-1.5 text-2xl leading-none font-semibold tracking-tight tabular-nums"
          :style="t.accent ? { color: t.accent } : undefined"
        >
          <CountUp :value="t.value" />
        </p>
        <p class="mt-1.5 text-[11px] muted">{{ t.hint }}</p>
      </component>
    </section>

    <section v-if="pipeline.length" class="glass space-y-3 px-4 py-4">
      <h2 class="text-[13px] font-medium">处理管道</h2>
      <dl class="stagger grid grid-cols-2 gap-x-6 gap-y-2 md:grid-cols-4">
        <div v-for="p in pipeline" :key="p.k" class="flex items-baseline justify-between gap-2">
          <dt class="text-[12px] muted">{{ p.k }}</dt>
          <dd
            class="text-sm font-medium tabular-nums"
            :style="p.k === 'LLM 失败' && p.v > 0 ? { color: 'var(--warn)' } : undefined"
          >
            <CountUp :value="p.v" :duration="260" />
          </dd>
        </div>
      </dl>

      <div
        v-if="hasLlmDiag"
        role="status"
        class="rounded-xl border px-3.5 py-3 text-[12.5px]"
        style="border-color: var(--warn-line); background: var(--warn-bg)"
      >
        <div class="flex flex-wrap items-center justify-between gap-2">
          <div class="flex items-center gap-2 font-medium" style="color: var(--warn)">
            <AlertTriangle class="h-4 w-4 shrink-0" aria-hidden="true" />
            <span>最近 LLM 调用失败</span>
            <span v-if="st?.llm?.last_error_at" class="text-[11px] font-normal tabular-nums opacity-85">
              · {{ fmtTime(st.llm.last_error_at) }}
            </span>
          </div>
          <RouterLink
            to="/admin/settings?tab=model"
            class="inline-flex items-center gap-1 text-[12px] font-medium underline underline-offset-2"
            style="color: var(--warn)"
          >
            <span>前往检查模型配置</span>
            <ArrowRight class="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
          </RouterLink>
        </div>
        <p
          v-if="st?.llm?.last_error"
          class="mt-1.5 break-all font-mono text-[11.5px] leading-5 dim"
        >
          {{ st.llm.last_error }}
        </p>
        <p v-else class="mt-1 text-[12px] dim">
          累计失败 {{ st?.llm?.failed ?? 0 }} 次，请检查模型接口地址、模型名称与 API Key 是否有效。
        </p>
      </div>
    </section>

    <!-- OneBot v11 连接实例实时在线态 -->
    <section v-if="!offlineMode" class="glass space-y-3 px-4 py-4">
      <div class="flex items-center justify-between gap-2">
        <div class="flex items-center gap-2">
          <Radio class="h-4 w-4 shrink-0 opacity-80" aria-hidden="true" />
          <h2 class="text-[13px] font-medium">OneBot v11 连接实例</h2>
        </div>
        <span class="text-[11px] muted">
          <template v-if="onebotInstances.length">
            在线 {{ onebotInstances.filter((i) => i.connected).length }} / {{ onebotInstances.length }}
          </template>
          <template v-else-if="legacyOnebotEntries.length">
            在线 {{ legacyOnebotEntries.filter((i) => i.connected).length }} / {{ legacyOnebotEntries.length }}
          </template>
          <template v-else>0 个实例</template>
        </span>
      </div>

      <ul v-if="onebotInstances.length" class="grid gap-2.5 sm:grid-cols-2">
        <li
          v-for="inst in onebotInstances"
          :key="inst.id"
          class="rounded-xl border border-[var(--line)] bg-[var(--field-bg)] px-3.5 py-3"
        >
          <div class="flex flex-wrap items-center gap-1.5">
            <span
              class="inline-block h-2 w-2 shrink-0 rounded-full"
              :style="{ background: inst.connected ? 'var(--ok)' : 'var(--danger)' }"
              aria-hidden="true"
            />
            <span class="truncate font-mono text-[13px] font-medium">{{ inst.id }}</span>
            <span :class="onebotModeBadge(inst.mode)">{{ onebotModeLabel(inst.mode) }}</span>
            <span class="ml-auto" :class="inst.connected ? 'badge badge-ok' : 'badge badge-danger'">
              {{ inst.connected ? '在线' : '离线' }}
            </span>
          </div>
          <div class="mt-2 flex flex-wrap items-center gap-1.5 text-[11.5px] muted">
            <span v-if="inst.self_id" class="font-mono dim">self_id: {{ inst.self_id }}</span>
            <span v-else class="muted">未上报 self_id</span>
            <span v-if="inst.use_for_push" class="badge badge-alt">推送</span>
            <span v-if="inst.bot_enabled" class="badge badge-accent">机器人</span>
            <span v-if="!inst.can_send" class="badge">禁止发送</span>
            <span v-if="inst.connected_at" class="ml-auto text-[11px] muted">
              连接于 {{ fmtTime(inst.connected_at) }}
            </span>
          </div>
        </li>
      </ul>

      <ul v-else-if="legacyOnebotEntries.length" class="grid gap-2.5 sm:grid-cols-2">
        <li
          v-for="entry in legacyOnebotEntries"
          :key="entry.key"
          class="flex items-center justify-between gap-2 rounded-xl border border-[var(--line)] bg-[var(--field-bg)] px-3.5 py-3"
        >
          <div class="flex items-center gap-2">
            <span
              class="inline-block h-2 w-2 shrink-0 rounded-full"
              :style="{ background: entry.connected ? 'var(--ok)' : 'var(--danger)' }"
              aria-hidden="true"
            />
            <span class="text-[13px] font-medium">{{ entry.label }}</span>
          </div>
          <span :class="entry.connected ? 'badge badge-ok' : 'badge'">{{ entry.value }}</span>
        </li>
      </ul>

      <p
        v-else
        class="rounded-xl border border-[var(--line)] bg-[var(--field-bg)] px-4 py-5 text-center text-[12px] muted"
      >
        暂无在线 OneBot v11 连接实例
      </p>
    </section>

    <section v-if="!offlineMode" class="glass space-y-3 px-4 py-4">
      <div class="flex items-center justify-between gap-2">
        <div class="flex items-center gap-2">
          <Radio class="h-4 w-4 shrink-0 opacity-80" aria-hidden="true" />
          <h2 class="text-[13px] font-medium">采集端心跳状态</h2>
        </div>
        <span class="text-[11px] muted">
          在线 {{ collectors.filter((c) => c.online).length }} / {{ collectors.length }}
        </span>
      </div>
      <p v-if="!collectors.length" class="rounded-xl border border-[var(--line)] bg-[var(--field-bg)] px-4 py-5 text-center text-[12px] muted">
        尚未收到采集端心跳上报
      </p>
      <ul v-else class="grid gap-2.5 sm:grid-cols-2">
        <li
          v-for="c in collectors"
          :key="c.id"
          class="rounded-xl border border-[var(--line)] bg-[var(--field-bg)] px-3.5 py-3"
        >
          <div class="flex flex-wrap items-center gap-2">
            <span
              class="inline-block h-2 w-2 shrink-0 rounded-full"
              :style="{ background: c.online ? 'var(--ok)' : 'var(--danger)' }"
              aria-hidden="true"
            />
            <span class="truncate text-[13px] font-medium">{{ c.name }}</span>
            <span class="badge">{{ c.platform === 'qq' ? 'QQ' : c.platform === 'wechat' ? '微信' : c.platform }}</span>
            <span v-if="c.version" class="badge font-mono">v{{ c.version }}</span>
            <span class="ml-auto" :class="c.online ? 'badge badge-ok' : 'badge badge-danger'">
              {{ c.online ? '在线' : '离线' }}
            </span>
          </div>
          <div class="mt-2 flex flex-wrap items-center gap-x-3 gap-y-1 text-[11.5px] muted">
            <span>最后心跳：{{ c.last_seen ? fmtTime(c.last_seen) : '未知' }}</span>
            <span v-if="c.meta && typeof c.meta.pending === 'number'">
              待发 {{ c.meta.pending }}
            </span>
            <span v-if="c.meta && typeof c.meta.forwarded === 'number'">
              已转发 {{ c.meta.forwarded }}
            </span>
          </div>
        </li>
      </ul>
    </section>

    <section class="space-y-2">
      <div class="flex items-center justify-between px-1">
        <h2 class="text-[12px] font-medium">最近重要</h2>
        <RouterLink to="/app/feed" class="text-[12px] muted">查看全部</RouterLink>
      </div>
      <p v-if="!important.length" class="glass px-4 py-6 text-center text-[13px] muted">
        {{ offlineMode ? '本地暂无缓存的重要消息' : '还没有判定为重要的消息' }}
      </p>
      <div class="stagger space-y-2">
        <article v-for="m in important" :key="m.id" class="glass lift px-4 py-3">
          <div class="flex flex-wrap items-center gap-2">
            <span class="badge badge-ok">重要</span>
            <span class="text-sm font-medium">{{ m.group_name || m.group_id }}</span>
            <span class="ml-auto text-[11px] muted">{{ fmtTime(m.ts) }}</span>
          </div>
          <p class="mt-1.5 text-[13px] leading-relaxed">{{ m.summary }}</p>
          <p v-if="m.deadline" class="mt-1 text-[11px]" style="color: var(--warn)">截止 {{ m.deadline }}</p>
        </article>
      </div>
    </section>

    <section v-if="pending.length" class="space-y-2">
      <div class="flex items-center justify-between px-1">
        <h2 class="text-[12px] font-medium" style="color: var(--warn)">
          待确认来源 · {{ pending.length }}
        </h2>
        <RouterLink to="/admin/sources" class="text-[12px] muted">去处理</RouterLink>
      </div>
      <div class="stagger space-y-2">
        <article v-for="s in pending.slice(0, 4)" :key="s.id" class="glass lift px-4 py-3">
          <div class="flex flex-wrap items-center gap-2">
            <span class="badge">{{ s.platform === 'qq' ? 'QQ' : '微信' }}</span>
            <span class="text-sm font-medium">{{ s.name || s.external_id }}</span>
            <span class="badge">{{ s.scope === 'group' ? '群' : '私聊' }}</span>
            <span class="ml-auto text-[11px] muted">{{ fmtTime(s.last_seen_at) }}</span>
          </div>
          <p v-if="s.preview" class="mt-1 truncate text-[12px] muted">{{ s.preview }}</p>
        </article>
      </div>
    </section>
  </div>
</template>
