<script setup lang="ts">
import { computed, nextTick, onMounted, onUnmounted, ref } from 'vue'
import { RouterLink, useRouter } from 'vue-router'
import {
  Activity,
  ArrowUpRight,
  Check,
  ChevronDown,
  ChevronUp,
  Copy,
  Eye,
  EyeOff,
  Pencil,
  Play,
  Plus,
  RefreshCw,
  Save,
  ShieldCheck,
  Square,
  Terminal,
  Trash2,
  Wifi,
  X,
} from 'lucide-vue-next'
import { fmtTime } from '../api'
import {
  deleteOneBotInstance,
  getCollectorsStatus,
  getDesktopConfig,
  getOneBotLogs,
  isTauriEnv,
  probeWxBridge,
  saveCollectorConfig,
  saveOneBotInstance,
  startOneBotInstance,
  stopOneBotInstance,
  type DesktopCollectorsStatus,
  type DesktopPublicConfig,
  type OneBotInstanceInput,
  type OneBotInstancePublicConfig,
  type OneBotInstanceStatus,
  type OneBotMode,
  type OneBotTransport,
  type WechatUserConfig,
} from '../desktop'

const router = useRouter()
const tauriDesktop = isTauriEnv()

const desktopConfig = ref<DesktopPublicConfig | null>(null)
const status = ref<DesktopCollectorsStatus | null>(null)
const loading = ref(true)
const savingInstance = ref(false)
const wxBusy = ref(false)
const savingWechat = ref(false)

const msg = ref('')
const err = ref('')

// 按实例 ID 维护独立操作状态
const busyIds = ref<Record<string, boolean>>({})
const deleteConfirmId = ref<string | null>(null)
const deletingId = ref<string | null>(null)
const copiedId = ref<string | null>(null)
let copyTimer: number | null = null

// 按实例 ID 维护日志展开与内容
const expandedLogIds = ref<Record<string, boolean>>({})
const instanceLogs = ref<Record<string, string[]>>({})
const logLoadingIds = ref<Record<string, boolean>>({})

// 新增 / 编辑实例表单
const editorOpen = ref(false)
const editingId = ref<string | null>(null)
const showAccessToken = ref(false)
const showCollectorToken = ref(false)
const formErr = ref('')
const editorHeadingRef = ref<HTMLElement | null>(null)

interface InstanceFormState {
  id: string
  name: string
  enabled: boolean
  auto_start: boolean
  mode: OneBotMode
  transport: OneBotTransport
  listen: string
  forward_url: string
  access_token: string
  clear_access_token: boolean
  collector_token: string
  upstream: string
  use_for_push: boolean
  bot_enabled: boolean
  has_access_token: boolean
  access_token_masked: string
  has_collector_token: boolean
  collector_token_masked: string
}

function defaultFormState(nextIndex = 1): InstanceFormState {
  const port = 6197 + nextIndex
  return {
    id: `onebot-${nextIndex}`,
    name: `OneBot 实例 ${nextIndex}`,
    enabled: true,
    auto_start: true,
    mode: 'receive_only',
    transport: 'reverse_ws',
    listen: `127.0.0.1:${port}`,
    forward_url: 'ws://127.0.0.1:3001',
    access_token: '',
    clear_access_token: false,
    collector_token: '',
    upstream: '',
    use_for_push: false,
    bot_enabled: false,
    has_access_token: false,
    access_token_masked: '',
    has_collector_token: false,
    collector_token_masked: '',
  }
}

const form = ref<InstanceFormState>(defaultFormState(1))

const wechatForm = ref<WechatUserConfig>({
  enabled: false,
  bridge_url: 'http://127.0.0.1:9000',
})

const configInstances = computed<OneBotInstancePublicConfig[]>(
  () => desktopConfig.value?.onebot_instances ?? [],
)

const statusInstances = computed<OneBotInstanceStatus[]>(
  () => status.value?.onebot_instances ?? [],
)

// 合并配置与运行态，确保所有已配置实例都可展示
interface MergedInstance {
  config: OneBotInstancePublicConfig | null
  runtime: OneBotInstanceStatus
}

const instances = computed<MergedInstance[]>(() => {
  const cfgMap = new Map(configInstances.value.map((c) => [c.id, c]))
  const runMap = new Map(statusInstances.value.map((r) => [r.id, r]))
  const orderedIds: string[] = []
  for (const c of configInstances.value) orderedIds.push(c.id)
  for (const r of statusInstances.value) {
    if (!cfgMap.has(r.id)) orderedIds.push(r.id)
  }

  return orderedIds.map((id) => {
    const cfg = cfgMap.get(id) ?? null
    const rt = runMap.get(id)
    const fallbackRuntime: OneBotInstanceStatus = {
      id,
      name: cfg?.name || id,
      running: false,
      configured: Boolean(cfg?.has_collector_token),
      mode: cfg?.mode || 'receive_only',
      transport: cfg?.transport || 'reverse_ws',
      listen: cfg?.listen || '127.0.0.1:6198',
      forward_url: cfg?.forward_url || '',
      ws_url: cfg?.listen ? `ws://${cfg.listen}/onebot/${id}` : '',
      use_for_push: cfg?.use_for_push ?? false,
      bot_enabled: cfg?.bot_enabled ?? false,
      client_connected: false,
      upstream_connected: false,
      self_id: null,
      pending: 0,
      dead: 0,
      forwarded: 0,
      failed: 0,
      blocked_sends: 0,
      last_heartbeat_at: null,
      last_error: null,
    }
    return {
      config: cfg,
      runtime: rt ?? fallbackRuntime,
    }
  })
})

const runningCount = computed(() => instances.value.filter((i) => i.runtime.running).length)
const connectedCount = computed(
  () => instances.value.filter((i) => i.runtime.client_connected).length,
)

const previewWsUrl = computed(() => {
  const listen = form.value.listen.trim() || '127.0.0.1:6198'
  const id = form.value.id.trim() || '<instance_id>'
  return `ws://${listen}/onebot/${id}`
})

const derivedUpstreamHint = computed(() => {
  const srv = desktopConfig.value?.server?.trim()
  const id = form.value.id.trim() || '<instance_id>'
  if (!srv) return `wss://your-server.example.com/onebot/${id}`
  const wsBase = srv.replace(/^https:\/\//i, 'wss://').replace(/^http:\/\//i, 'ws://').replace(/\/+$/, '')
  return `${wsBase}/onebot/${id}`
})

const listenPortConflict = computed(() => {
  if (form.value.transport !== 'reverse_ws') return ''
  const target = form.value.listen.trim().toLowerCase()
  if (!target) return ''
  const other = configInstances.value.find(
    (c) =>
      c.id !== editingId.value &&
      c.transport === 'reverse_ws' &&
      (c.listen || '').trim().toLowerCase() === target,
  )
  return other ? `当前监听地址与实例「${other.name || other.id}」冲突，请更换端口避免启动失败` : ''
})

function modeLabel(mode: OneBotMode): string {
  switch (mode) {
    case 'receive_only':
      return '只收不发 · 严格只读'
    case 'bidirectional':
      return '可收可发'
    case 'send_only':
      return '只发不收'
  }
}

function modeBadgeClass(mode: OneBotMode): string {
  switch (mode) {
    case 'receive_only':
      return 'badge badge-ok'
    case 'bidirectional':
      return 'badge badge-accent'
    case 'send_only':
      return 'badge badge-alt'
  }
}

function transportLabel(transport: OneBotTransport): string {
  return transport === 'forward_ws' ? '正向 WS' : '反向 WS'
}

function onModeChange(mode: OneBotMode) {
  form.value.mode = mode
  if (mode === 'receive_only') {
    form.value.use_for_push = false
    form.value.bot_enabled = false
  } else if (mode === 'send_only') {
    // 只发不收默认开启推送出口与机器人下行
    if (!editingId.value) {
      form.value.use_for_push = true
      form.value.bot_enabled = true
    }
  }
}

function nextAvailableIndex(): number {
  let idx = configInstances.value.length + 1
  const usedIds = new Set(configInstances.value.map((c) => c.id))
  while (usedIds.has(`onebot-${idx}`)) {
    idx += 1
  }
  return idx
}

function nextAvailableListen(): string {
  const used = new Set(
    configInstances.value
      .filter((c) => c.transport === 'reverse_ws')
      .map((c) => (c.listen || '').trim().toLowerCase()),
  )
  let port = 6198
  while (used.has(`127.0.0.1:${port}`)) {
    port += 1
  }
  return `127.0.0.1:${port}`
}

async function openCreateForm() {
  const idx = nextAvailableIndex()
  const base = defaultFormState(idx)
  base.listen = nextAvailableListen()
  form.value = base
  editingId.value = null
  showAccessToken.value = false
  showCollectorToken.value = false
  formErr.value = ''
  editorOpen.value = true
  await nextTick()
  editorHeadingRef.value?.focus()
}

async function openEditForm(item: MergedInstance) {
  const cfg = item.config
  const rt = item.runtime
  const mode: OneBotMode = cfg?.mode ?? rt.mode
  form.value = {
    id: rt.id,
    name: cfg?.name ?? rt.name,
    enabled: cfg?.enabled ?? true,
    auto_start: cfg?.auto_start ?? true,
    mode,
    transport: cfg?.transport ?? rt.transport,
    listen: cfg?.listen || rt.listen || '127.0.0.1:6198',
    forward_url: cfg?.forward_url || rt.forward_url || 'ws://127.0.0.1:3001',
    access_token: '',
    clear_access_token: false,
    collector_token: '',
    upstream: cfg?.upstream || '',
    use_for_push: mode === 'receive_only' ? false : (cfg?.use_for_push ?? rt.use_for_push),
    bot_enabled: mode === 'receive_only' ? false : (cfg?.bot_enabled ?? rt.bot_enabled),
    has_access_token: Boolean(cfg?.has_access_token),
    access_token_masked: cfg?.access_token_masked || '',
    has_collector_token: Boolean(cfg?.has_collector_token ?? rt.configured),
    collector_token_masked: cfg?.collector_token_masked || '',
  }
  editingId.value = rt.id
  showAccessToken.value = false
  showCollectorToken.value = false
  formErr.value = ''
  editorOpen.value = true
  await nextTick()
  editorHeadingRef.value?.focus()
}

function closeEditor() {
  editorOpen.value = false
  editingId.value = null
  formErr.value = ''
}

function applyPublicConfig(cfg: DesktopPublicConfig) {
  desktopConfig.value = cfg
  wechatForm.value = {
    enabled: cfg.wechat.enabled,
    bridge_url: cfg.wechat.bridge_url ?? 'http://127.0.0.1:9000',
  }
}

async function loadAll() {
  if (!tauriDesktop) {
    loading.value = false
    return
  }
  loading.value = true
  err.value = ''
  try {
    const [cfg, st] = await Promise.all([getDesktopConfig(), getCollectorsStatus()])
    if (cfg) applyPublicConfig(cfg)
    if (st) status.value = st
  } catch (e: any) {
    err.value = e?.message || '读取采集中心状态失败'
  } finally {
    loading.value = false
  }
}

function isValidIpv4Loopback(ip: string): boolean {
  const m = ip.match(/^127\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/)
  if (!m) return false
  return Number(m[1]) <= 255 && Number(m[2]) <= 255 && Number(m[3]) <= 255
}

function isLoopbackHost(host: string): boolean {
  if (host === 'localhost' || host === '[::1]') return true
  if (isValidIpv4Loopback(host)) return true
  const mapped = host.match(/^\[::ffff:(127\.\d{1,3}\.\d{1,3}\.\d{1,3})\]$/)
  return Boolean(mapped && isValidIpv4Loopback(mapped[1]))
}

function validateForm(): string {
  const id = form.value.id.trim()
  const name = form.value.name.trim()
  if (!name) return '请填写实例名称'
  if (!id) return '请填写实例 ID'
  if (!/^[a-zA-Z0-9][a-zA-Z0-9_-]{0,31}$/.test(id)) {
    return '实例 ID 仅支持 1–32 位字母、数字、连字符或下划线，且须以字母或数字开头'
  }
  if (!editingId.value && configInstances.value.some((c) => c.id === id)) {
    return `实例 ID「${id}」已存在，请换一个标识`
  }
  if (form.value.transport === 'reverse_ws') {
    const listen = form.value.listen.trim()
    if (!listen.startsWith('[') && (listen.match(/:/g)?.length ?? 0) > 1) {
      return 'IPv6 地址请用方括号包裹，例如 [::1]:6198'
    }
    const hostPortMatch = listen.match(/^(\[[^\]]+\]|[^:\s]+):(\d{1,5})$/)
    if (!hostPortMatch) {
      return '反向 WS 模式下请填写有效的本机监听地址（如 127.0.0.1:6198）'
    }
    const host = hostPortMatch[1].toLowerCase()
    const port = Number(hostPortMatch[2])
    if (!isLoopbackHost(host)) {
      return '反向 WS 监听地址仅允许本机回环地址（127.0.0.0/8、localhost、[::1] 或 [::ffff:127.x.y.z]），禁止监听 0.0.0.0 等外部地址'
    }
    if (!Number.isInteger(port) || port < 1 || port > 65535) {
      return '监听端口须在 1–65535 之间'
    }
  } else {
    const fwd = form.value.forward_url.trim()
    if (!/^wss?:\/\/\S+$/i.test(fwd)) {
      return '正向 WS 模式下请填写以 ws:// 或 wss:// 开头的协议端地址'
    }
  }
  return ''
}

async function onSaveInstance() {
  formErr.value = ''
  const validationError = validateForm()
  if (validationError) {
    formErr.value = validationError
    return
  }

  savingInstance.value = true
  err.value = ''
  msg.value = ''
  try {
    const isReadonly = form.value.mode === 'receive_only'
    const payload: OneBotInstanceInput = {
      id: form.value.id.trim(),
      name: form.value.name.trim(),
      enabled: form.value.enabled,
      auto_start: form.value.auto_start,
      mode: form.value.mode,
      transport: form.value.transport,
      listen: form.value.listen.trim() || '127.0.0.1:6198',
      forward_url: form.value.forward_url.trim(),
      upstream: isReadonly ? '' : form.value.upstream.trim(),
      use_for_push: isReadonly ? false : form.value.use_for_push,
      bot_enabled: isReadonly ? false : form.value.bot_enabled,
    }
    const at = form.value.access_token.trim()
    if (form.value.clear_access_token) {
      payload.clear_access_token = true
    } else if (at) {
      payload.access_token = at
    }
    const ct = form.value.collector_token.trim()
    if (ct) {
      payload.collector_token = ct
    }

    const cfg = await saveOneBotInstance(payload)
    applyPublicConfig(cfg)
    const st = await getCollectorsStatus()
    if (st) status.value = st
    msg.value = editingId.value
      ? `已更新实例「${payload.name}」`
      : `已新增实例「${payload.name}」`
    closeEditor()
  } catch (e: any) {
    formErr.value = e?.message || '保存 OneBot 实例失败'
  } finally {
    savingInstance.value = false
  }
}

async function onToggleInstance(rt: OneBotInstanceStatus) {
  if (busyIds.value[rt.id]) return
  busyIds.value = { ...busyIds.value, [rt.id]: true }
  err.value = ''
  msg.value = ''
  try {
    status.value = rt.running
      ? await stopOneBotInstance(rt.id)
      : await startOneBotInstance(rt.id)
    const next = status.value.onebot_instances?.find((i) => i.id === rt.id)
    const running = next ? next.running : !rt.running
    msg.value = running ? `实例「${rt.name || rt.id}」已启动` : `实例「${rt.name || rt.id}」已停止`
  } catch (e: any) {
    err.value = e?.message || `操作实例「${rt.name || rt.id}」失败`
  } finally {
    busyIds.value = { ...busyIds.value, [rt.id]: false }
  }
}

async function onConfirmDelete(rt: OneBotInstanceStatus) {
  if (deletingId.value) return
  deletingId.value = rt.id
  err.value = ''
  msg.value = ''
  try {
    const cfg = await deleteOneBotInstance(rt.id)
    applyPublicConfig(cfg)
    const st = await getCollectorsStatus()
    if (st) status.value = st
    deleteConfirmId.value = null
    if (editingId.value === rt.id) closeEditor()
    msg.value = `已删除实例「${rt.name || rt.id}」`
  } catch (e: any) {
    err.value = e?.message || `删除实例「${rt.name || rt.id}」失败`
  } finally {
    deletingId.value = null
  }
}

async function refreshInstanceLogs(id: string) {
  if (!tauriDesktop) return
  logLoadingIds.value = { ...logLoadingIds.value, [id]: true }
  try {
    const lines = await getOneBotLogs(id)
    instanceLogs.value = { ...instanceLogs.value, [id]: lines.slice(-80) }
  } catch (e: any) {
    err.value = e?.message || '读取实例日志失败'
  } finally {
    logLoadingIds.value = { ...logLoadingIds.value, [id]: false }
  }
}

async function toggleInstanceLogs(id: string) {
  const nextOpen = !expandedLogIds.value[id]
  expandedLogIds.value = { ...expandedLogIds.value, [id]: nextOpen }
  if (nextOpen && !instanceLogs.value[id]) {
    await refreshInstanceLogs(id)
  }
}

async function copyUrl(id: string, text: string) {
  if (!text) return
  try {
    if (navigator.clipboard?.writeText) {
      await navigator.clipboard.writeText(text)
    } else {
      const ta = document.createElement('textarea')
      ta.value = text
      ta.style.position = 'fixed'
      ta.style.opacity = '0'
      document.body.appendChild(ta)
      ta.select()
      document.execCommand('copy')
      ta.remove()
    }
    copiedId.value = id
    if (copyTimer !== null) window.clearTimeout(copyTimer)
    copyTimer = window.setTimeout(() => {
      copiedId.value = null
      copyTimer = null
    }, 2000)
  } catch {
    err.value = '复制失败，请手动选中地址复制'
  }
}

function buildLegacyRelayPayload() {
  const r = desktopConfig.value?.relay
  return {
    enabled: r?.enabled ?? false,
    auto_start: r?.auto_start ?? false,
    listen: r?.listen || '127.0.0.1:6198',
    account: r?.account || 'default',
    collector_token: '',
    upstream: r?.upstream || '',
  }
}

async function onSaveWechat() {
  savingWechat.value = true
  err.value = ''
  msg.value = ''
  try {
    const cfg = await saveCollectorConfig({
      relay: buildLegacyRelayPayload(),
      wechat: {
        ...wechatForm.value,
        bridge_url: (wechatForm.value.bridge_url ?? '').trim() || 'http://127.0.0.1:9000',
      },
    })
    applyPublicConfig(cfg)
    const st = await getCollectorsStatus()
    if (st) status.value = st
    msg.value = '微信采集配置已保存'
  } catch (e: any) {
    err.value = e?.message || '保存微信采集配置失败'
  } finally {
    savingWechat.value = false
  }
}

async function onProbeWechat() {
  wxBusy.value = true
  err.value = ''
  msg.value = ''
  try {
    const cfg = await saveCollectorConfig({
      relay: buildLegacyRelayPayload(),
      wechat: {
        ...wechatForm.value,
        bridge_url: (wechatForm.value.bridge_url ?? '').trim() || 'http://127.0.0.1:9000',
      },
    })
    applyPublicConfig(cfg)
    status.value = await probeWxBridge()
    msg.value = status.value.wechat.reachable
      ? 'wx-bridge 连通正常'
      : status.value.wechat.last_error || 'wx-bridge 未连通'
  } catch (e: any) {
    err.value = e?.message || '检测微信采集桥失败'
  } finally {
    wxBusy.value = false
  }
}

function onKeydown(e: KeyboardEvent) {
  if (e.key === 'Escape' && editorOpen.value && !savingInstance.value) {
    closeEditor()
  }
}

onMounted(() => {
  window.addEventListener('keydown', onKeydown)
  void loadAll()
})

onUnmounted(() => {
  window.removeEventListener('keydown', onKeydown)
  if (copyTimer !== null) {
    window.clearTimeout(copyTimer)
    copyTimer = null
  }
})
</script>

<template>
  <div class="mx-auto max-w-4xl space-y-4 stagger">
    <header class="flex flex-wrap items-end justify-between gap-3">
      <div class="min-w-0">
        <h1 class="text-xl font-semibold tracking-tight">本机采集中心</h1>
        <p class="mt-0.5 text-[12px] leading-5 muted">
          由用户自行运行任意标准 OneBot v11 协议端（支持 NapCat、LLOneBot、Lagrange 等任意标准实现），在此按需添加 1~N 个通用连接实例，不区分固定账号角色。
        </p>
      </div>
      <div v-if="tauriDesktop" class="flex shrink-0 flex-wrap items-center gap-2">
        <button
          type="button"
          class="btn min-h-[44px]"
          :disabled="loading"
          @click="loadAll"
        >
          <RefreshCw
            class="h-4 w-4 shrink-0"
            :class="{ 'animate-spin': loading }"
            aria-hidden="true"
          />
          <span>刷新</span>
        </button>
        <button
          type="button"
          class="btn btn-primary min-h-[44px]"
          @click="openCreateForm"
        >
          <Plus class="h-4 w-4 shrink-0" aria-hidden="true" />
          <span>新增 OneBot 实例</span>
        </button>
      </div>
    </header>

    <section v-if="!tauriDesktop" class="glass space-y-3 px-6 py-10 text-center">
      <p class="text-sm font-medium">本机采集中心仅在桌面客户端可用</p>
      <p class="text-[12px] muted">
        当前处于普通网页浏览器中，无法管理本机通用 OneBot v11 连接实例或检测本地微信采集桥。请在 FlashHub 桌面客户端中打开此页面。
      </p>
      <div class="pt-1">
        <button
          type="button"
          class="btn btn-primary min-h-[44px]"
          @click="router.push('/app/feed')"
        >
          返回分类信息流
        </button>
      </div>
    </section>

    <template v-else>
      <p
        v-if="err"
        role="alert"
        class="glass px-4 py-3 text-[13px]"
        style="color: var(--danger)"
      >
        {{ err }}
      </p>
      <p
        v-if="msg"
        role="status"
        aria-live="polite"
        class="glass px-4 py-3 text-[13px]"
        style="color: var(--ok)"
      >
        {{ msg }}
      </p>

      <!-- 总览条 -->
      <section class="glass flex flex-wrap items-center justify-between gap-3 px-4 py-3">
        <div class="flex flex-wrap items-center gap-2 text-[12.5px]">
          <Activity class="h-4 w-4 shrink-0 opacity-80" aria-hidden="true" />
          <span class="font-medium">通用 OneBot v11 接入实例</span>
          <span class="badge tabular-nums">共 {{ instances.length }} 个</span>
          <span class="badge badge-ok tabular-nums">运行中 {{ runningCount }}</span>
          <span class="badge badge-alt tabular-nums">协议端在线 {{ connectedCount }}</span>
        </div>
        <RouterLink
          to="/admin/settings"
          class="inline-flex items-center gap-1 text-[12px] dim hover:text-[var(--fg)]"
        >
          <span>管理端 → 系统设置（机器人指令与触发策略）</span>
          <ArrowUpRight class="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
        </RouterLink>
      </section>

      <!-- 新增 / 编辑实例表单 -->
      <section
        v-if="editorOpen"
        class="glass space-y-4 px-4 py-4"
        aria-labelledby="onebot-editor-title"
      >
        <div class="flex items-center justify-between gap-2 border-b border-[var(--line)] pb-3">
          <div>
            <h2
              id="onebot-editor-title"
              ref="editorHeadingRef"
              tabindex="-1"
              class="text-[15px] font-semibold outline-none"
            >
              {{ editingId ? `编辑 OneBot 实例 · ${form.name || editingId}` : '新增通用 OneBot v11 实例' }}
            </h2>
            <p class="mt-0.5 text-[11.5px] muted">
              本页仅配置本机接入、鉴权与上下行通道权限；机器人指令与群聊触发规则请前往管理端设置。
            </p>
          </div>
          <button
            type="button"
            class="btn min-h-[40px] shrink-0"
            aria-label="关闭表单"
            :disabled="savingInstance"
            @click="closeEditor"
          >
            <X class="h-4 w-4 shrink-0" aria-hidden="true" />
            <span>取消</span>
          </button>
        </div>

        <p
          v-if="formErr"
          role="alert"
          class="rounded-xl border px-3.5 py-2.5 text-[12.5px]"
          style="color: var(--danger); border-color: var(--danger-line); background: var(--danger-bg)"
        >
          {{ formErr }}
        </p>

        <form class="space-y-4" novalidate @submit.prevent="onSaveInstance">
          <!-- 基本信息 -->
          <div class="grid gap-3 sm:grid-cols-2">
            <label class="block">
              <span class="text-[12px] font-medium dim">实例名称 <span style="color: var(--danger)">*</span></span>
              <input
                v-model="form.name"
                type="text"
                required
                maxlength="48"
                class="field mt-1 min-h-[44px]"
                placeholder="例如：主采集通道 / 推送通道"
                @input="formErr = ''"
              />
            </label>
            <label class="block">
              <span class="text-[12px] font-medium dim">
                实例 ID <span style="color: var(--danger)">*</span>
                <span v-if="editingId" class="ml-1 text-[11px] muted">（编辑时锁定防误改）</span>
              </span>
              <input
                v-model="form.id"
                type="text"
                required
                pattern="[a-zA-Z0-9][a-zA-Z0-9_-]{0,31}"
                :disabled="Boolean(editingId)"
                class="field mt-1 min-h-[44px] font-mono text-[13px] disabled:opacity-60"
                placeholder="onebot-1"
                autocorrect="off"
                autocapitalize="none"
                spellcheck="false"
                @input="formErr = ''"
              />
            </label>
          </div>

          <!-- 启用 / 自启开关 -->
          <div class="grid gap-2.5 sm:grid-cols-2">
            <label class="switch-row">
              <span class="min-w-0">
                <span class="block text-[13px] font-medium">启用该实例</span>
                <span class="block text-[11.5px] muted">关闭后保留配置，不参与本机采集与连接</span>
              </span>
              <input
                v-model="form.enabled"
                type="checkbox"
                role="switch"
                :aria-checked="form.enabled ? 'true' : 'false'"
                class="fh-switch mt-0.5"
              />
            </label>
            <label class="switch-row">
              <span class="min-w-0">
                <span class="block text-[13px] font-medium">随桌面端自动启动</span>
                <span class="block text-[11.5px] muted">打开 FlashHub 桌面客户端时自动拉起</span>
              </span>
              <input
                v-model="form.auto_start"
                type="checkbox"
                role="switch"
                :aria-checked="form.auto_start ? 'true' : 'false'"
                class="fh-switch mt-0.5"
              />
            </label>
          </div>

          <!-- 收发模式三选一 -->
          <fieldset class="space-y-2">
            <legend class="text-[12px] font-medium dim">收发模式（决定本实例的采集与发送边界）</legend>
            <div class="grid gap-2.5 sm:grid-cols-3">
              <label class="policy-option">
                <input
                  type="radio"
                  name="onebot-mode"
                  value="receive_only"
                  :checked="form.mode === 'receive_only'"
                  class="sr-only"
                  @change="onModeChange('receive_only')"
                />
                <span class="flex items-center justify-between gap-2 text-[13px] font-medium">
                  <span>只收不发（严格只读）</span>
                  <Check
                    v-if="form.mode === 'receive_only'"
                    class="h-4 w-4 shrink-0"
                    style="color: var(--accent)"
                    aria-hidden="true"
                  />
                </span>
                <span class="text-[11.5px] leading-4 muted">
                  仅采集入库，双端代码硬禁止一切主动发送，适合主号安全监听
                </span>
              </label>

              <label class="policy-option">
                <input
                  type="radio"
                  name="onebot-mode"
                  value="bidirectional"
                  :checked="form.mode === 'bidirectional'"
                  class="sr-only"
                  @change="onModeChange('bidirectional')"
                />
                <span class="flex items-center justify-between gap-2 text-[13px] font-medium">
                  <span>可收可发</span>
                  <Check
                    v-if="form.mode === 'bidirectional'"
                    class="h-4 w-4 shrink-0"
                    style="color: var(--accent)"
                    aria-hidden="true"
                  />
                </span>
                <span class="text-[11.5px] leading-4 muted">
                  采集消息入库，同时支持作为推送出口与机器人指令 / 问答回复
                </span>
              </label>

              <label class="policy-option">
                <input
                  type="radio"
                  name="onebot-mode"
                  value="send_only"
                  :checked="form.mode === 'send_only'"
                  class="sr-only"
                  @change="onModeChange('send_only')"
                />
                <span class="flex items-center justify-between gap-2 text-[13px] font-medium">
                  <span>只发不收</span>
                  <Check
                    v-if="form.mode === 'send_only'"
                    class="h-4 w-4 shrink-0"
                    style="color: var(--accent)"
                    aria-hidden="true"
                  />
                </span>
                <span class="text-[11.5px] leading-4 muted">
                  绝不采集消息入库，默认用于推送与主人私聊指令 / 提问
                </span>
              </label>
            </div>
          </fieldset>

          <!-- 接入方式二选一 -->
          <fieldset class="space-y-2">
            <legend class="text-[12px] font-medium dim">协议端接入方式</legend>
            <div class="grid gap-2.5 sm:grid-cols-2">
              <label class="policy-option">
                <input
                  v-model="form.transport"
                  type="radio"
                  name="onebot-transport"
                  value="reverse_ws"
                  class="sr-only"
                />
                <span class="flex items-center justify-between gap-2 text-[13px] font-medium">
                  <span>反向 WS（推荐）</span>
                  <Check
                    v-if="form.transport === 'reverse_ws'"
                    class="h-4 w-4 shrink-0"
                    style="color: var(--accent)"
                    aria-hidden="true"
                  />
                </span>
                <span class="text-[11.5px] leading-4 muted">
                  由本机采集中心监听端口，协议端主动连入，断线重连更稳
                </span>
              </label>

              <label class="policy-option">
                <input
                  v-model="form.transport"
                  type="radio"
                  name="onebot-transport"
                  value="forward_ws"
                  class="sr-only"
                />
                <span class="flex items-center justify-between gap-2 text-[13px] font-medium">
                  <span>正向 WS</span>
                  <Check
                    v-if="form.transport === 'forward_ws'"
                    class="h-4 w-4 shrink-0"
                    style="color: var(--accent)"
                    aria-hidden="true"
                  />
                </span>
                <span class="text-[11.5px] leading-4 muted">
                  由本机采集中心主动连接协议端开放的 WebSocket 服务端地址
                </span>
              </label>
            </div>
          </fieldset>

          <!-- 传输地址配置 -->
          <div v-if="form.transport === 'reverse_ws'" class="space-y-2">
            <label class="block">
              <span class="text-[12px] font-medium dim">本机监听地址（多实例请使用不同端口避免冲突）</span>
              <input
                v-model="form.listen"
                type="text"
                required
                class="field mt-1 min-h-[44px] font-mono text-[13px]"
                placeholder="127.0.0.1:6198"
                autocorrect="off"
                autocapitalize="none"
                spellcheck="false"
                @input="formErr = ''"
              />
            </label>
            <p
              v-if="listenPortConflict"
              role="alert"
              class="text-[12px]"
              style="color: var(--warn)"
            >
              {{ listenPortConflict }}
            </p>
            <div class="rounded-xl border border-[var(--line)] bg-[var(--field-bg)] px-3 py-2.5 text-[12px]">
              <span class="muted">协议端反向 WS 填写地址预览：</span>
              <code class="ml-1 font-mono select-all">{{ previewWsUrl }}</code>
            </div>
          </div>

          <div v-else class="space-y-1">
            <label class="block">
              <span class="text-[12px] font-medium dim">协议端正向 WS 地址</span>
              <input
                v-model="form.forward_url"
                type="text"
                required
                class="field mt-1 min-h-[44px] font-mono text-[13px]"
                placeholder="ws://127.0.0.1:3001"
                autocorrect="off"
                autocapitalize="none"
                spellcheck="false"
                @input="formErr = ''"
              />
            </label>
            <p class="text-[11.5px] muted">请填写通用 OneBot v11 协议端暴露的 WebSocket 服务地址。</p>
          </div>

          <!-- 鉴权与服务端参数 -->
          <div class="grid gap-3 sm:grid-cols-2">
            <div class="space-y-1.5">
              <label class="block">
                <span class="text-[12px] font-medium dim">
                  OneBot access_token（选填）
                  <span v-if="form.has_access_token && !form.clear_access_token" class="badge badge-ok ml-1">
                    已配置 {{ form.access_token_masked || '****' }}
                  </span>
                </span>
                <div class="mt-1 flex gap-2">
                  <input
                    v-model="form.access_token"
                    :type="showAccessToken ? 'text' : 'password'"
                    :disabled="form.clear_access_token"
                    class="field min-h-[44px] flex-1 font-mono text-[13px] disabled:opacity-50"
                    :placeholder="
                      form.has_access_token
                        ? '留空保留已保存令牌'
                        : '与协议端配置的 access_token 一致'
                    "
                    autocorrect="off"
                    autocapitalize="none"
                    spellcheck="false"
                  />
                  <button
                    type="button"
                    class="btn min-h-[44px] shrink-0"
                    :aria-label="showAccessToken ? '隐藏 access_token' : '显示 access_token'"
                    @click="showAccessToken = !showAccessToken"
                  >
                    <EyeOff v-if="showAccessToken" class="h-4 w-4" aria-hidden="true" />
                    <Eye v-else class="h-4 w-4" aria-hidden="true" />
                  </button>
                </div>
              </label>
              <label
                v-if="form.has_access_token"
                class="inline-flex min-h-[32px] cursor-pointer items-center gap-2 text-[12px] muted"
              >
                <input
                  v-model="form.clear_access_token"
                  type="checkbox"
                  class="h-4 w-4 accent-[var(--danger)]"
                />
                <span>清除已保存的 access_token</span>
              </label>
            </div>

            <div class="space-y-1.5">
              <label class="block">
                <span class="text-[12px] font-medium dim">
                  服务端采集令牌（collector_token）
                  <span v-if="form.has_collector_token" class="badge badge-ok ml-1">
                    已配置 {{ form.collector_token_masked || '****' }}
                  </span>
                </span>
                <div class="mt-1 flex gap-2">
                  <input
                    v-model="form.collector_token"
                    :type="showCollectorToken ? 'text' : 'password'"
                    class="field min-h-[44px] flex-1 font-mono text-[13px]"
                    :placeholder="
                      form.has_collector_token
                        ? '留空保留已保存令牌'
                        : '与服务端配置的 collector_token 一致'
                    "
                    autocorrect="off"
                    autocapitalize="none"
                    spellcheck="false"
                  />
                  <button
                    type="button"
                    class="btn min-h-[44px] shrink-0"
                    :aria-label="showCollectorToken ? '隐藏采集令牌' : '显示采集令牌'"
                    @click="showCollectorToken = !showCollectorToken"
                  >
                    <EyeOff v-if="showCollectorToken" class="h-4 w-4" aria-hidden="true" />
                    <Eye v-else class="h-4 w-4" aria-hidden="true" />
                  </button>
                </div>
              </label>
              <p class="text-[11.5px] muted">留空保存将保留原令牌，输入新值将覆盖。</p>
            </div>
          </div>

          <!-- 上游 WS 覆写地址（receive_only 时隐藏） -->
          <label v-if="form.mode !== 'receive_only'" class="block">
            <span class="text-[12px] font-medium dim">上游 WS 覆写地址（选填）</span>
            <input
              v-model="form.upstream"
              type="text"
              class="field mt-1 min-h-[44px] font-mono text-[13px]"
              :placeholder="`留空自动推导：${derivedUpstreamHint}`"
              autocorrect="off"
              autocapitalize="none"
              spellcheck="false"
            />
            <p class="mt-1 text-[11.5px] muted">
              留空时自动根据当前已连接服务器推导 <code class="font-mono">{{ derivedUpstreamHint }}</code>。
            </p>
          </label>

          <!-- 本实例下行能力开关 -->
          <div class="space-y-2.5 rounded-xl border border-[var(--line)] bg-[var(--field-bg)] p-3.5">
            <div class="flex flex-wrap items-center justify-between gap-2">
              <span class="text-[12.5px] font-medium">本实例下行能力开关</span>
              <RouterLink
                to="/admin/settings"
                class="inline-flex items-center gap-1 text-[11.5px] dim hover:text-[var(--fg)]"
              >
                <span>前往管理端 → 系统设置调整指令与触发开关</span>
                <ArrowUpRight class="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
              </RouterLink>
            </div>

            <div
              v-if="form.mode === 'receive_only'"
              class="flex items-start gap-2 rounded-lg border px-3 py-2 text-[12px]"
              style="border-color: var(--ok-line); background: var(--ok-bg); color: var(--ok)"
            >
              <ShieldCheck class="mt-0.5 h-4 w-4 shrink-0" aria-hidden="true" />
              <span>
                已选择「只收不发（严格只读）」模式：下方推送与机器人回复开关已自动关闭并锁定，双端代码层强制拦截一切主动发送调用。
              </span>
            </div>

            <div class="grid gap-2.5 sm:grid-cols-2">
              <label
                class="switch-row"
                :class="{ 'switch-row-disabled': form.mode === 'receive_only' }"
              >
                <span class="min-w-0">
                  <span class="block text-[13px] font-medium">允许作为推送出口</span>
                  <span class="block text-[11.5px] muted">允许服务端通过此实例推送重要消息提醒</span>
                </span>
                <input
                  v-model="form.use_for_push"
                  type="checkbox"
                  role="switch"
                  :disabled="form.mode === 'receive_only'"
                  :aria-checked="form.use_for_push ? 'true' : 'false'"
                  class="fh-switch mt-0.5"
                />
              </label>

              <label
                class="switch-row"
                :class="{ 'switch-row-disabled': form.mode === 'receive_only' }"
              >
                <span class="min-w-0">
                  <span class="block text-[13px] font-medium">允许本实例机器人回复</span>
                  <span class="block text-[11.5px] muted">允许此实例响应机器人快捷指令与智能问答</span>
                </span>
                <input
                  v-model="form.bot_enabled"
                  type="checkbox"
                  role="switch"
                  :disabled="form.mode === 'receive_only'"
                  :aria-checked="form.bot_enabled ? 'true' : 'false'"
                  class="fh-switch mt-0.5"
                />
              </label>
            </div>
          </div>

          <div class="flex flex-wrap justify-end gap-2 pt-1">
            <button
              type="button"
              class="btn min-h-[44px]"
              :disabled="savingInstance"
              @click="closeEditor"
            >
              取消
            </button>
            <button
              type="submit"
              class="btn btn-primary min-h-[44px]"
              :disabled="savingInstance"
            >
              <Save class="h-4 w-4 shrink-0" aria-hidden="true" />
              <span>{{ savingInstance ? '保存中…' : editingId ? '保存修改' : '创建实例' }}</span>
            </button>
          </div>
        </form>
      </section>

      <div v-if="loading && !status" class="glass px-6 py-10 text-center text-[13px] muted">
        正在读取本机采集实例状态…
      </div>

      <template v-else>
        <!-- 空态引导 -->
        <section
          v-if="!instances.length && !editorOpen"
          class="glass space-y-3 px-6 py-10 text-center"
        >
          <p class="text-sm font-medium">尚未添加任何 OneBot v11 连接实例</p>
          <p class="mx-auto max-w-md text-[12px] leading-5 muted">
            先启动您使用的任意标准 OneBot v11 协议端（如 NapCat、LLOneBot、Lagrange 等），再点击下方按钮新建一个只读采集或可收可发实例。
          </p>
          <div class="pt-1">
            <button
              type="button"
              class="btn btn-primary min-h-[44px]"
              @click="openCreateForm"
            >
              <Plus class="h-4 w-4 shrink-0" aria-hidden="true" />
              <span>新增第一个 OneBot 实例</span>
            </button>
          </div>
        </section>

        <!-- 多实例卡片列表 -->
        <div v-if="instances.length" class="space-y-3">
          <article
            v-for="item in instances"
            :key="item.runtime.id"
            class="glass space-y-3.5 px-4 py-4"
          >
            <!-- 顶部标题 + 徽标 + 操作按钮 -->
            <div class="flex flex-wrap items-start justify-between gap-3">
              <div class="min-w-0 space-y-1.5">
                <div class="flex flex-wrap items-center gap-2">
                  <h2 class="truncate text-[15px] font-semibold">
                    {{ item.runtime.name || item.runtime.id }}
                  </h2>
                  <span class="badge font-mono">{{ item.runtime.id }}</span>
                  <span :class="modeBadgeClass(item.runtime.mode)">
                    {{ modeLabel(item.runtime.mode) }}
                  </span>
                  <span class="badge">{{ transportLabel(item.runtime.transport) }}</span>
                  <span :class="item.runtime.running ? 'badge badge-ok' : 'badge'">
                    {{ item.runtime.running ? '运行中' : '已停止' }}
                  </span>
                  <span v-if="!item.runtime.configured" class="badge badge-warn">
                    未配置采集令牌
                  </span>
                </div>

                <!-- 双态连接指示灯 + self_id + 下行能力 -->
                <div class="flex flex-wrap items-center gap-x-4 gap-y-1 text-[12px]">
                  <span class="inline-flex items-center gap-1.5">
                    <span
                      class="inline-block h-2 w-2 shrink-0 rounded-full"
                      :style="{
                        background: item.runtime.client_connected
                          ? 'var(--ok)'
                          : item.runtime.running
                            ? 'var(--warn)'
                            : 'var(--fg-mute)',
                      }"
                      aria-hidden="true"
                    />
                    <span :class="item.runtime.client_connected ? 'dim' : 'muted'">
                      协议端：{{ item.runtime.client_connected ? '已连接' : item.runtime.running ? '等待接入' : '未连接' }}
                    </span>
                  </span>

                  <span class="inline-flex items-center gap-1.5">
                    <span
                      class="inline-block h-2 w-2 shrink-0 rounded-full"
                      :style="{
                        background:
                          item.runtime.mode === 'receive_only'
                            ? 'var(--ok)'
                            : item.runtime.upstream_connected
                              ? 'var(--ok)'
                              : item.runtime.running
                                ? 'var(--warn)'
                                : 'var(--fg-mute)',
                      }"
                      aria-hidden="true"
                    />
                    <span class="muted">
                      服务端上游：
                      <template v-if="item.runtime.mode === 'receive_only'">仅入库不连上游</template>
                      <template v-else>{{ item.runtime.upstream_connected ? '已连接' : '未连接' }}</template>
                    </span>
                  </span>

                  <span v-if="item.runtime.self_id" class="font-mono text-[11.5px] dim">
                    self_id: {{ item.runtime.self_id }}
                  </span>

                  <span v-if="item.runtime.use_for_push" class="badge badge-alt">推送出口</span>
                  <span v-if="item.runtime.bot_enabled" class="badge badge-accent">机器人回复</span>
                </div>
              </div>

              <!-- 操作按钮组 -->
              <div class="flex shrink-0 flex-wrap items-center gap-2">
                <button
                  type="button"
                  class="btn min-h-[40px]"
                  :class="item.runtime.running ? 'btn-danger' : 'btn-primary'"
                  :disabled="Boolean(busyIds[item.runtime.id])"
                  @click="onToggleInstance(item.runtime)"
                >
                  <Square v-if="item.runtime.running" class="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
                  <Play v-else class="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
                  <span>
                    {{
                      busyIds[item.runtime.id]
                        ? '处理中…'
                        : item.runtime.running
                          ? '停止'
                          : '启动'
                    }}
                  </span>
                </button>
                <button
                  type="button"
                  class="btn min-h-[40px]"
                  @click="openEditForm(item)"
                >
                  <Pencil class="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
                  <span>编辑</span>
                </button>
                <button
                  type="button"
                  class="btn min-h-[40px]"
                  :aria-expanded="Boolean(expandedLogIds[item.runtime.id])"
                  @click="toggleInstanceLogs(item.runtime.id)"
                >
                  <Terminal class="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
                  <span>日志</span>
                  <ChevronUp
                    v-if="expandedLogIds[item.runtime.id]"
                    class="h-3.5 w-3.5 shrink-0 muted"
                    aria-hidden="true"
                  />
                  <ChevronDown v-else class="h-3.5 w-3.5 shrink-0 muted" aria-hidden="true" />
                </button>
                <button
                  type="button"
                  class="btn btn-danger min-h-[40px]"
                  :disabled="deletingId === item.runtime.id"
                  @click="deleteConfirmId = deleteConfirmId === item.runtime.id ? null : item.runtime.id"
                >
                  <Trash2 class="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
                  <span>删除</span>
                </button>
              </div>
            </div>

            <!-- 行内二次确认删除条（禁用 window.confirm） -->
            <div
              v-if="deleteConfirmId === item.runtime.id"
              role="group"
              aria-label="确认删除实例"
              aria-live="polite"
              class="flex flex-wrap items-center justify-between gap-2.5 rounded-xl border px-3.5 py-2.5"
              style="border-color: var(--danger-line); background: var(--danger-bg)"
            >
              <p class="text-[12.5px]" style="color: var(--danger)">
                确认删除实例「{{ item.runtime.name || item.runtime.id }}」？将立即停止该实例并移除本机配置。
              </p>
              <div class="flex shrink-0 items-center gap-2">
                <button
                  type="button"
                  class="btn btn-danger min-h-[38px]"
                  :disabled="deletingId === item.runtime.id"
                  @click="onConfirmDelete(item.runtime)"
                >
                  {{ deletingId === item.runtime.id ? '删除中…' : '确认删除' }}
                </button>
                <button
                  type="button"
                  class="btn min-h-[38px]"
                  :disabled="deletingId === item.runtime.id"
                  @click="deleteConfirmId = null"
                >
                  取消
                </button>
              </div>
            </div>

            <!-- 只读防线安心提示 -->
            <div
              v-if="item.runtime.mode === 'receive_only'"
              class="flex flex-wrap items-center justify-between gap-2 rounded-xl border px-3.5 py-2 text-[12px]"
              style="border-color: var(--ok-line); background: var(--ok-bg); color: var(--ok)"
            >
              <span class="inline-flex items-center gap-1.5 font-medium">
                <ShieldCheck class="h-4 w-4 shrink-0" aria-hidden="true" />
                <span>严格只读防线生效中 · 代码层已拦截 {{ item.runtime.blocked_sends }} 次发送</span>
              </span>
              <span class="text-[11.5px] opacity-85">绝不主动发言</span>
            </div>

            <!-- 接入地址栏（反向 WS 一键复制 / 正向 WS 展示目标） -->
            <div class="rounded-xl border border-[var(--line)] bg-[var(--field-bg)] px-3 py-2.5">
              <div class="flex flex-wrap items-center justify-between gap-2">
                <div class="min-w-0 flex-1">
                  <div class="text-[11px] muted">
                    {{
                      item.runtime.transport === 'reverse_ws'
                        ? '本地 OneBot v11 反向 WS 接入地址（填进任意标准协议端）'
                        : '协议端正向 WS 连接目标'
                    }}
                  </div>
                  <div class="mt-0.5 truncate font-mono text-[13px] select-all">
                    {{
                      item.runtime.transport === 'reverse_ws'
                        ? item.runtime.ws_url || `ws://${item.runtime.listen}/onebot/${item.runtime.id}`
                        : item.runtime.forward_url || '未填写'
                    }}
                  </div>
                </div>
                <button
                  v-if="item.runtime.transport === 'reverse_ws'"
                  type="button"
                  class="btn min-h-[38px] shrink-0"
                  @click="
                    copyUrl(
                      item.runtime.id,
                      item.runtime.ws_url || `ws://${item.runtime.listen}/onebot/${item.runtime.id}`,
                    )
                  "
                >
                  <Check v-if="copiedId === item.runtime.id" class="h-4 w-4 shrink-0" aria-hidden="true" />
                  <Copy v-else class="h-4 w-4 shrink-0" aria-hidden="true" />
                  <span>{{ copiedId === item.runtime.id ? '已复制' : '复制地址' }}</span>
                </button>
              </div>
            </div>

            <!-- 4 格队列与防线指标 -->
            <dl class="grid grid-cols-2 gap-2 sm:grid-cols-4">
              <div class="rounded-xl border border-[var(--line)] bg-[var(--field-bg)] px-3 py-2">
                <dt class="text-[11px] muted">待发送</dt>
                <dd class="mt-0.5 text-base font-semibold tabular-nums">{{ item.runtime.pending }}</dd>
              </div>
              <div class="rounded-xl border border-[var(--line)] bg-[var(--field-bg)] px-3 py-2">
                <dt class="text-[11px] muted">已转发</dt>
                <dd class="mt-0.5 text-base font-semibold tabular-nums" style="color: var(--ok)">
                  {{ item.runtime.forwarded }}
                </dd>
              </div>
              <div class="rounded-xl border border-[var(--line)] bg-[var(--field-bg)] px-3 py-2">
                <dt class="text-[11px] muted">死信队列</dt>
                <dd class="mt-0.5 text-base font-semibold tabular-nums" style="color: var(--danger)">
                  {{ item.runtime.dead }}
                </dd>
              </div>
              <div class="rounded-xl border border-[var(--line)] bg-[var(--field-bg)] px-3 py-2">
                <dt class="text-[11px] muted">已拦截发送</dt>
                <dd
                  class="mt-0.5 text-base font-semibold tabular-nums"
                  :style="{ color: item.runtime.blocked_sends > 0 ? 'var(--ok)' : 'var(--fg)' }"
                >
                  {{ item.runtime.blocked_sends }}
                </dd>
              </div>
            </dl>

            <!-- 心跳与脱敏错误 -->
            <div class="flex flex-wrap items-center justify-between gap-2 text-[11.5px] muted">
              <span>
                最近心跳：{{
                  item.runtime.last_heartbeat_at ? fmtTime(item.runtime.last_heartbeat_at) : '尚未上报'
                }}
              </span>
              <span v-if="item.runtime.failed > 0" style="color: var(--warn)">
                累计失败：{{ item.runtime.failed }}
              </span>
            </div>

            <p
              v-if="item.runtime.last_error"
              class="rounded-xl border px-3 py-2 text-[12px]"
              style="color: var(--danger); border-color: var(--danger-line); background: var(--danger-bg)"
            >
              最近错误：{{ item.runtime.last_error }}
            </p>

            <!-- 每实例独立日志面板 -->
            <div v-if="expandedLogIds[item.runtime.id]" class="border-t border-[var(--line)] pt-3">
              <div class="mb-2 flex items-center justify-between gap-2">
                <span class="text-[12px] font-medium dim">
                  实例运行日志（最近 80 条 · 已脱敏）
                </span>
                <button
                  type="button"
                  class="btn min-h-[36px] shrink-0"
                  :disabled="Boolean(logLoadingIds[item.runtime.id])"
                  @click="refreshInstanceLogs(item.runtime.id)"
                >
                  <RefreshCw
                    class="h-3.5 w-3.5 shrink-0"
                    :class="{ 'animate-spin': logLoadingIds[item.runtime.id] }"
                    aria-hidden="true"
                  />
                  <span>刷新日志</span>
                </button>
              </div>
              <pre
                v-if="(instanceLogs[item.runtime.id] || []).length"
                class="max-h-64 overflow-auto rounded-xl border border-[var(--line)] bg-[var(--field-bg)] p-3 font-mono text-[11.5px] leading-5 whitespace-pre-wrap break-all dim"
              >{{ (instanceLogs[item.runtime.id] || []).join('\n') }}</pre>
              <p
                v-else
                class="rounded-xl border border-[var(--line)] bg-[var(--field-bg)] px-4 py-5 text-center text-[12px] muted"
              >
                {{ logLoadingIds[item.runtime.id] ? '正在读取日志…' : '暂无该实例运行日志' }}
              </p>
            </div>
          </article>
        </div>

        <!-- 微信采集卡片（保持兼容） -->
        <section v-if="status" class="glass space-y-4 px-4 py-4">
          <div class="flex flex-wrap items-center justify-between gap-3">
            <div class="min-w-0">
              <div class="flex flex-wrap items-center gap-2">
                <Wifi class="h-4 w-4 shrink-0 opacity-80" aria-hidden="true" />
                <h2 class="text-[14px] font-semibold">微信采集（wx-bridge）</h2>
                <span
                  :class="
                    !wechatForm.enabled
                      ? 'badge'
                      : status.wechat.reachable
                        ? 'badge badge-ok'
                        : 'badge badge-warn'
                  "
                >
                  {{
                    !wechatForm.enabled
                      ? '未启用'
                      : status.wechat.reachable
                        ? '已连通'
                        : '未连通'
                  }}
                </span>
              </div>
              <p class="mt-1 text-[11.5px] muted">
                <template v-if="status.wechat.last_checked_at">
                  最近检测 {{ fmtTime(status.wechat.last_checked_at) }}
                </template>
                <template v-else>尚未检测本地桥连通性</template>
              </p>
            </div>

            <button
              type="button"
              class="btn min-h-[44px] shrink-0"
              :disabled="wxBusy"
              @click="onProbeWechat"
            >
              <RefreshCw
                class="h-4 w-4 shrink-0"
                :class="{ 'animate-spin': wxBusy }"
                aria-hidden="true"
              />
              <span>{{ wxBusy ? '检测中…' : '检测连通' }}</span>
            </button>
          </div>

          <form class="space-y-3" @submit.prevent="onSaveWechat">
            <label class="switch-row">
              <span class="min-w-0">
                <span class="block text-[13px] font-medium">启用本地微信采集桥</span>
                <span class="block text-[11.5px] muted">通过本机 wx-bridge 转发微信消息</span>
              </span>
              <input
                v-model="wechatForm.enabled"
                type="checkbox"
                role="switch"
                :aria-checked="wechatForm.enabled ? 'true' : 'false'"
                class="fh-switch mt-0.5"
              />
            </label>

            <div class="flex flex-col gap-2 sm:flex-row">
              <input
                v-model="wechatForm.bridge_url"
                type="url"
                class="field min-h-[44px] flex-1 font-mono text-[13px]"
                placeholder="http://127.0.0.1:9000"
                aria-label="微信采集桥地址"
              />
              <button
                type="submit"
                class="btn btn-primary min-h-[44px] shrink-0"
                :disabled="savingWechat"
              >
                <Save class="h-4 w-4 shrink-0" aria-hidden="true" />
                <span>{{ savingWechat ? '保存中…' : '保存配置' }}</span>
              </button>
            </div>
          </form>

          <p
            v-if="status.wechat.last_error"
            class="rounded-xl border px-3 py-2 text-[12px]"
            style="color: var(--warn); border-color: var(--warn-line); background: var(--warn-bg)"
          >
            检测结果：{{ status.wechat.last_error }}
          </p>

          <div
            class="rounded-xl border border-[var(--line)] bg-[var(--field-bg)] px-3.5 py-2.5 text-[12px] leading-5 muted"
          >
            下一版（v0.2.3）将接入本机微信 4.2.x 原生只读增量采集。
          </div>
        </section>
      </template>
    </template>
  </div>
</template>
