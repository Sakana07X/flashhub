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
  Image as ImageIcon,
  KeyRound,
  Pencil,
  Play,
  Plus,
  RefreshCw,
  Save,
  ScanSearch,
  ShieldCheck,
  SlidersHorizontal,
  Square,
  Terminal,
  Trash2,
  Wifi,
  X,
} from 'lucide-vue-next'
import { fmtTime, getSessionCollectorAllowed, getToken, syncDesktopSessionWithServer } from '../api'
import {
  captureWechatMediaKey,
  deleteOneBotInstance,
  formatDesktopError,
  getCollectorsStatus,
  getDesktopConfig,
  getOneBotLogs,
  getWechatLogs,
  isTauriEnv,
  probeWxBridge,
  rescanWechatKeys,
  saveOneBotInstance,
  saveWechatConfig,
  startOneBotInstance,
  startWechatCollector,
  stopOneBotInstance,
  stopWechatCollector,
  type DesktopCollectorsStatus,
  type DesktopPublicConfig,
  type OneBotInstanceInput,
  type OneBotInstancePublicConfig,
  type OneBotInstanceStatus,
  type OneBotMode,
  type OneBotTransport,
  type WechatCapabilitiesStatus,
  type WechatCollectorMode,
  type WechatCollectorStatus,
  type WechatConfigInput,
  type WechatPublicConfig,
} from '../desktop'
import { offlineState } from '../offline'

const router = useRouter()
const tauriDesktop = isTauriEnv()
const hasToken = computed(() => Boolean(getToken()))
const sessionCanCollect = ref<boolean | null>(getSessionCollectorAllowed())

const desktopConfig = ref<DesktopPublicConfig | null>(null)
const status = ref<DesktopCollectorsStatus | null>(null)
const loading = ref(true)
const savingInstance = ref(false)
const wxToggleBusy = ref(false)
const wxScanBusy = ref(false)
const wxMediaBusy = ref(false)
const wxProbeBusy = ref(false)
const savingWechat = ref(false)
const wechatConfigOpen = ref(false)
const wechatConfigHeadingRef = ref<HTMLElement | null>(null)
const wechatAdvancedDetailsRef = ref<HTMLDetailsElement | null>(null)
const wechatTokenInputRef = ref<HTMLInputElement | null>(null)
const wechatFormErr = ref('')
const wechatShowCollectorToken = ref(false)
const manualKeyInput = ref('')
const showManualKey = ref(false)
const manualKeyErr = ref('')
const wechatLogsOpen = ref(false)
const wechatLogs = ref<string[]>([])
const wechatLogsLoading = ref(false)
let pollTimer: number | null = null
let pollInFlight = false
let syncSeq = 0
let loadInFlightCount = 0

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

interface WechatFormState {
  mode: WechatCollectorMode
  enabled: boolean
  auto_start: boolean
  data_dir: string
  account: string
  backfill_hours: number
  include_groups: boolean
  include_private: boolean
  collector_token: string
  clear_collector_token: boolean
  has_collector_token: boolean
  collector_token_masked: string
  bridge_url: string
}

function defaultWechatFormState(): WechatFormState {
  return {
    mode: 'native',
    enabled: false,
    auto_start: false,
    data_dir: '',
    account: '',
    backfill_hours: 24,
    include_groups: true,
    include_private: false,
    collector_token: '',
    clear_collector_token: false,
    has_collector_token: false,
    collector_token_masked: '',
    bridge_url: 'http://127.0.0.1:9000',
  }
}

function normalizeWechatMode(mode?: string | null): WechatCollectorMode {
  return mode === 'wx-bridge' ? 'wx-bridge' : 'native'
}

const wechatForm = ref<WechatFormState>(defaultWechatFormState())
const wechatBackfillInput = ref('24')
const wechatAllowedChatsText = ref('')

const wechatBackfillError = computed(() => {
  const raw = wechatBackfillInput.value.trim()
  if (!raw) return '请填写 0–168 之间的整数小时数'
  if (!/^\d+$/.test(raw)) return '首次回填窗口须为 0–168 之间的非负整数'
  const n = Number(raw)
  if (!Number.isSafeInteger(n) || n < 0 || n > 168) {
    return '首次回填窗口须在 0–168 小时之间'
  }
  return ''
})

const wechatStatus = computed<WechatCollectorStatus>(() => {
  const raw = status.value?.wechat as Partial<WechatCollectorStatus> | undefined
  const rawCaps = raw?.capabilities as Partial<WechatCapabilitiesStatus> | undefined
  return {
    enabled: Boolean(raw?.enabled ?? desktopConfig.value?.wechat?.enabled ?? false),
    auto_start: Boolean(raw?.auto_start ?? desktopConfig.value?.wechat?.auto_start ?? false),
    running: Boolean(raw?.running ?? false),
    configured: Boolean(raw?.configured ?? false),
    auth_mode: raw?.auth_mode,
    mode: normalizeWechatMode(raw?.mode ?? desktopConfig.value?.wechat?.mode),
    bridge_url: raw?.bridge_url || desktopConfig.value?.wechat?.bridge_url || 'http://127.0.0.1:9000',
    reachable: Boolean(raw?.reachable ?? false),
    wechat_running: Boolean(raw?.wechat_running ?? false),
    wechat_version: raw?.wechat_version ?? null,
    data_dir: raw?.data_dir ?? null,
    account: raw?.account ?? null,
    key_source: raw?.key_source || 'none',
    capabilities: {
      key_found: Boolean(rawCaps?.key_found ?? false),
      schema_ok: Boolean(rawCaps?.schema_ok ?? false),
      realtime: Boolean(rawCaps?.realtime ?? false),
      history: Boolean(rawCaps?.history ?? false),
      media: Boolean(rawCaps?.media ?? false),
    },
    decrypted_dbs: Number.isFinite(raw?.decrypted_dbs) ? Number(raw?.decrypted_dbs) : 0,
    pending: Number.isFinite(raw?.pending) ? Number(raw?.pending) : 0,
    dead: Number.isFinite(raw?.dead) ? Number(raw?.dead) : 0,
    forwarded: Number.isFinite(raw?.forwarded) ? Number(raw?.forwarded) : 0,
    failed: Number.isFinite(raw?.failed) ? Number(raw?.failed) : 0,
    last_heartbeat_at: raw?.last_heartbeat_at ?? null,
    last_checked_at: raw?.last_checked_at ?? null,
    last_error: raw?.last_error ?? null,
  }
})

const wechatCapabilityItems = computed(() => {
  const caps = wechatStatus.value.capabilities
  return [
    { key: 'key_found', label: '密钥就绪', active: caps.key_found },
    { key: 'schema_ok', label: 'Schema 适配', active: caps.schema_ok },
    { key: 'realtime', label: '实时增量', active: caps.realtime },
    { key: 'history', label: '历史回填', active: caps.history },
    { key: 'media', label: '图片解密', active: caps.media },
  ]
})

function keySourceLabel(source?: string | null): string {
  switch (source) {
    case 'memory':
      return '内存只读'
    case 'pe_static':
      return 'PE 静态'
    case 'manual':
      return '手动输入'
    case 'none':
    case '':
    case null:
    case undefined:
      return '未获取'
    default:
      return source
  }
}

function formatDataDir(raw?: string | null): string {
  const trimmed = (raw || '').trim()
  if (!trimmed) return '未检测到数据目录'
  const masked = trimmed
    .replace(/([A-Za-z]:\\Users\\)([^\\]+)/i, '$1***')
    .replace(/(\/(?:Users|home)\/)([^/]+)/i, '$1***')
  if (masked.length <= 48) return masked
  return `${masked.slice(0, 22)}…${masked.slice(-22)}`
}

function formatWechatVersion(ver?: string | null): string {
  const v = (ver || '').trim()
  if (!v) return ''
  return v.startsWith('v') || v.startsWith('V') ? v : `v${v}`
}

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
  if (desktopConfig.value !== null) {
    for (const c of configInstances.value) orderedIds.push(c.id)
  } else {
    for (const r of statusInstances.value) orderedIds.push(r.id)
  }

  return orderedIds.map((id) => {
    const cfg = cfgMap.get(id) ?? null
    const rt = runMap.get(id)
    const fallbackRuntime: OneBotInstanceStatus = {
      id,
      name: cfg?.name || id,
      running: false,
      configured: Boolean(cfg?.has_collector_token || status.value?.has_session_token),
      auth_mode: cfg?.has_collector_token
        ? 'custom_token'
        : status.value?.has_session_token
          ? 'session'
          : 'none',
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

function syncWechatFormFromConfig(raw?: Partial<WechatPublicConfig> | null) {
  const hours =
    typeof raw?.backfill_hours === 'number' &&
    Number.isInteger(raw.backfill_hours) &&
    raw.backfill_hours >= 0 &&
    raw.backfill_hours <= 168
      ? raw.backfill_hours
      : 24
  wechatForm.value = {
    mode: normalizeWechatMode(raw?.mode),
    enabled: Boolean(raw?.enabled ?? false),
    auto_start: Boolean(raw?.auto_start ?? false),
    data_dir: raw?.data_dir ?? '',
    account: raw?.account ?? '',
    backfill_hours: hours,
    include_groups: raw?.include_groups ?? true,
    include_private: raw?.include_private ?? false,
    collector_token: '',
    clear_collector_token: false,
    has_collector_token: Boolean(raw?.has_collector_token ?? false),
    collector_token_masked: raw?.collector_token_masked ?? '',
    bridge_url: raw?.bridge_url || 'http://127.0.0.1:9000',
  }
  wechatBackfillInput.value = String(hours)
  wechatAllowedChatsText.value = Array.isArray(raw?.allowed_chats)
    ? raw.allowed_chats.join('\n')
    : ''
}

function applyPublicConfig(cfg: DesktopPublicConfig) {
  desktopConfig.value = cfg
  syncWechatFormFromConfig(cfg.wechat)
}

async function loadAll() {
  if (!tauriDesktop) {
    loading.value = false
    return
  }
  const reqSeq = ++syncSeq
  loadInFlightCount += 1
  loading.value = true
  err.value = ''
  try {
    const serverSyncPromise =
      !offlineState.active && getToken()
        ? syncDesktopSessionWithServer()
        : Promise.resolve(sessionCanCollect.value)
    const [cfg, st, allowed] = await Promise.all([
      getDesktopConfig(),
      getCollectorsStatus(),
      serverSyncPromise,
    ])
    if (reqSeq !== syncSeq) return
    sessionCanCollect.value = allowed
    if (cfg) applyPublicConfig(cfg)
    if (st) status.value = st
    if (
      (allowed === true && st && !st.has_session_token) ||
      (allowed === false && st && st.has_session_token)
    ) {
      const refreshed = await getCollectorsStatus()
      if (refreshed && reqSeq === syncSeq) {
        status.value = refreshed
      }
    }
  } catch (e: unknown) {
    if (reqSeq === syncSeq) {
      err.value = formatDesktopError(e, '读取采集中心状态失败')
    }
  } finally {
    loadInFlightCount = Math.max(0, loadInFlightCount - 1)
    loading.value = loadInFlightCount > 0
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

    syncSeq += 1
    const cfg = await saveOneBotInstance(payload)
    applyPublicConfig(cfg)
    const refreshSeq = ++syncSeq
    const st = await getCollectorsStatus()
    if (st && refreshSeq === syncSeq) status.value = st
    msg.value = editingId.value
      ? `已更新实例「${payload.name}」`
      : `已新增实例「${payload.name}」`
    closeEditor()
  } catch (e: unknown) {
    formErr.value = formatDesktopError(e, '保存 OneBot 实例失败')
  } finally {
    savingInstance.value = false
  }
}

async function onToggleInstance(rt: OneBotInstanceStatus) {
  if (busyIds.value[rt.id]) return
  busyIds.value = { ...busyIds.value, [rt.id]: true }
  err.value = ''
  msg.value = ''
  const reqSeq = ++syncSeq
  try {
    const nextStatus = rt.running
      ? await stopOneBotInstance(rt.id)
      : await startOneBotInstance(rt.id)
    if (reqSeq === syncSeq) {
      status.value = nextStatus
    }
    const next = nextStatus.onebot_instances?.find((i) => i.id === rt.id)
    const running = next ? next.running : !rt.running
    msg.value = running ? `实例「${rt.name || rt.id}」已启动` : `实例「${rt.name || rt.id}」已停止`
  } catch (e: unknown) {
    err.value = formatDesktopError(e, `操作实例「${rt.name || rt.id}」失败`)
  } finally {
    busyIds.value = { ...busyIds.value, [rt.id]: false }
  }
}

async function onConfirmDelete(rt: OneBotInstanceStatus) {
  if (deletingId.value) return
  deletingId.value = rt.id
  err.value = ''
  msg.value = ''
  syncSeq += 1
  try {
    const cfg = await deleteOneBotInstance(rt.id)
    applyPublicConfig(cfg)
    if (status.value?.onebot_instances) {
      status.value = {
        ...status.value,
        onebot_instances: status.value.onebot_instances.filter((item) => item.id !== rt.id),
      }
    }
    const nextBusy = { ...busyIds.value }
    delete nextBusy[rt.id]
    busyIds.value = nextBusy
    const nextExpanded = { ...expandedLogIds.value }
    delete nextExpanded[rt.id]
    expandedLogIds.value = nextExpanded
    const nextLogs = { ...instanceLogs.value }
    delete nextLogs[rt.id]
    instanceLogs.value = nextLogs
    const nextLogLoading = { ...logLoadingIds.value }
    delete nextLogLoading[rt.id]
    logLoadingIds.value = nextLogLoading

    deleteConfirmId.value = null
    if (editingId.value === rt.id) closeEditor()
    msg.value = `已删除实例「${rt.name || rt.id}」`

    const refreshSeq = ++syncSeq
    try {
      const st = await getCollectorsStatus()
      if (st && refreshSeq === syncSeq) status.value = st
    } catch {
      /* 删除已落盘，状态刷新失败交由后台轮询恢复 */
    }
  } catch (e: unknown) {
    err.value = formatDesktopError(e, `删除实例「${rt.name || rt.id}」失败`)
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
  } catch (e: unknown) {
    err.value = formatDesktopError(e, '读取实例日志失败')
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

function clearManualKeyState() {
  manualKeyInput.value = ''
  showManualKey.value = false
  manualKeyErr.value = ''
}

async function toggleWechatConfig() {
  const nextOpen = !wechatConfigOpen.value
  wechatConfigOpen.value = nextOpen
  wechatFormErr.value = ''
  if (nextOpen) {
    syncWechatFormFromConfig(desktopConfig.value?.wechat)
    wechatShowCollectorToken.value = false
    await nextTick()
    wechatConfigHeadingRef.value?.focus()
  } else {
    clearManualKeyState()
  }
}

async function openWechatConfigForToken(guideMessage?: string) {
  if (!wechatConfigOpen.value) {
    syncWechatFormFromConfig(desktopConfig.value?.wechat)
    wechatShowCollectorToken.value = false
    wechatConfigOpen.value = true
  }
  if (guideMessage) {
    wechatFormErr.value = guideMessage
  } else {
    wechatFormErr.value = ''
  }
  await nextTick()
  if (wechatAdvancedDetailsRef.value) {
    wechatAdvancedDetailsRef.value.open = true
  }
  await nextTick()
  wechatConfigHeadingRef.value?.scrollIntoView({ behavior: 'smooth', block: 'start' })
  if (wechatTokenInputRef.value && !wechatTokenInputRef.value.disabled) {
    wechatTokenInputRef.value.focus({ preventScroll: true })
  } else {
    wechatConfigHeadingRef.value?.focus({ preventScroll: true })
  }
}

function closeWechatConfig() {
  wechatConfigOpen.value = false
  wechatFormErr.value = ''
  clearManualKeyState()
}

function buildWechatConfigPayload(): { payload?: WechatConfigInput; error?: string } {
  if (wechatBackfillError.value) {
    return { error: wechatBackfillError.value }
  }
  const backfillHours = Number(wechatBackfillInput.value.trim())
  const bridgeUrl = (wechatForm.value.bridge_url ?? '').trim() || 'http://127.0.0.1:9000'
  if (wechatForm.value.mode === 'wx-bridge' && !/^https?:\/\/\S+$/i.test(bridgeUrl)) {
    return { error: 'wx-bridge 地址须以 http:// 或 https:// 开头' }
  }

  const allowedChats = wechatAllowedChatsText.value
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter(Boolean)

  const payload: WechatConfigInput = {
    mode: wechatForm.value.mode,
    enabled: wechatForm.value.enabled,
    auto_start: wechatForm.value.auto_start,
    data_dir: wechatForm.value.data_dir.trim(),
    account: wechatForm.value.account.trim(),
    backfill_hours: backfillHours,
    include_groups: wechatForm.value.include_groups,
    include_private: wechatForm.value.include_private,
    allowed_chats: allowedChats,
    bridge_url: bridgeUrl,
  }

  const token = wechatForm.value.collector_token.trim()
  if (wechatForm.value.clear_collector_token) {
    payload.clear_collector_token = true
  } else if (token) {
    payload.collector_token = token
  }

  return { payload }
}

async function onSaveWechat() {
  wechatFormErr.value = ''
  const { payload, error } = buildWechatConfigPayload()
  if (error || !payload) {
    wechatFormErr.value = error || '微信采集配置校验未通过'
    return
  }

  savingWechat.value = true
  err.value = ''
  msg.value = ''
  syncSeq += 1
  try {
    const cfg = await saveWechatConfig(payload)
    applyPublicConfig(cfg)
    const refreshSeq = ++syncSeq
    const st = await getCollectorsStatus()
    if (st && refreshSeq === syncSeq) status.value = st
    msg.value = '微信采集配置已保存'
    closeWechatConfig()
  } catch (e: unknown) {
    wechatFormErr.value = formatDesktopError(e, '保存微信采集配置失败')
  } finally {
    savingWechat.value = false
  }
}

async function onToggleWechat() {
  if (wxToggleBusy.value) return
  const wasRunning = wechatStatus.value.running
  if (!wasRunning && wechatStatus.value.mode === 'native' && !wechatStatus.value.configured) {
    msg.value = ''
    await openWechatConfigForToken(
      '请先登录服务器（或展开高级配置填写独立采集令牌），完成后即可启动采集。',
    )
    return
  }
  wxToggleBusy.value = true
  err.value = ''
  msg.value = ''
  const reqSeq = ++syncSeq
  try {
    const nextStatus = wasRunning ? await stopWechatCollector() : await startWechatCollector()
    if (reqSeq === syncSeq) {
      status.value = nextStatus
    }
    msg.value = nextStatus.wechat.running ? '微信采集已启动' : '微信采集已停止'
  } catch (e: unknown) {
    err.value = formatDesktopError(e, '切换微信采集运行态失败')
  } finally {
    wxToggleBusy.value = false
  }
}

async function onRescanWechatKeys() {
  if (wxScanBusy.value) return
  wxScanBusy.value = true
  err.value = ''
  msg.value = ''
  const reqSeq = ++syncSeq
  try {
    const nextStatus = await rescanWechatKeys(null)
    if (reqSeq === syncSeq) {
      status.value = nextStatus
    }
    msg.value = nextStatus.wechat.capabilities.key_found
      ? `密钥扫描完成（来源：${keySourceLabel(nextStatus.wechat.key_source)}）`
      : nextStatus.wechat.last_error || '已完成密钥扫描，暂未发现可用密钥'
  } catch (e: unknown) {
    err.value = formatDesktopError(e, '重新扫描微信密钥失败')
  } finally {
    wxScanBusy.value = false
  }
}

async function onCaptureWechatMediaKey() {
  if (wxMediaBusy.value) return
  wxMediaBusy.value = true
  err.value = ''
  msg.value = ''
  const reqSeq = ++syncSeq
  try {
    const nextStatus = await captureWechatMediaKey()
    if (nextStatus && reqSeq === syncSeq) {
      status.value = nextStatus
    }
    if (nextStatus?.wechat?.capabilities?.media) {
      msg.value = '图片解密密钥捕获成功（仅驻留内存），后续新图片将自动解密'
    } else {
      err.value =
        nextStatus?.wechat?.last_error ||
        '暂未捕获到图片密钥：请先在微信窗口中点开任意两张图片，再点击此按钮重试'
    }
  } catch (e: unknown) {
    err.value = formatDesktopError(e, '捕获微信图片密钥失败')
  } finally {
    wxMediaBusy.value = false
  }
}

async function onApplyManualKey() {
  manualKeyErr.value = ''
  const rawKey = manualKeyInput.value.trim()
  if (!rawKey) {
    manualKeyErr.value = '请输入 64 位 / 96 位 hex、x\'...\' 或 JSON 密钥映射'
    return
  }
  // 提交后立刻清空输入框，绝不保留在页面状态中
  manualKeyInput.value = ''
  showManualKey.value = false

  wxScanBusy.value = true
  err.value = ''
  msg.value = ''
  const reqSeq = ++syncSeq
  try {
    const nextStatus = await rescanWechatKeys(rawKey)
    if (reqSeq === syncSeq) {
      status.value = nextStatus
    }
    msg.value = nextStatus.wechat.capabilities.key_found
      ? '手动密钥验真通过并已载入内存（不会写入磁盘配置）'
      : nextStatus.wechat.last_error || '手动密钥已提交验真，但尚未匹配当前数据库'
  } catch (e: unknown) {
    manualKeyErr.value = formatDesktopError(e, '手动密钥验真失败')
  } finally {
    wxScanBusy.value = false
  }
}

async function onProbeWechat() {
  if (wxProbeBusy.value) return
  err.value = ''
  msg.value = ''
  if (wechatConfigOpen.value) {
    const savedBridgeUrl = (
      desktopConfig.value?.wechat?.bridge_url ||
      wechatStatus.value.bridge_url ||
      'http://127.0.0.1:9000'
    ).trim()
    const editedBridgeUrl = (wechatForm.value.bridge_url ?? '').trim() || 'http://127.0.0.1:9000'
    if (editedBridgeUrl !== savedBridgeUrl) {
      wechatFormErr.value = 'Bridge 地址已修改但尚未保存，请先点击「保存微信配置」后再测试连通性'
      return
    }
  }
  wxProbeBusy.value = true
  const reqSeq = ++syncSeq
  try {
    const nextStatus = await probeWxBridge()
    if (reqSeq === syncSeq) {
      status.value = nextStatus
    }
    msg.value = nextStatus.wechat.reachable
      ? 'wx-bridge 连通正常'
      : nextStatus.wechat.last_error || 'wx-bridge 未连通'
  } catch (e: unknown) {
    err.value = formatDesktopError(e, '检测微信采集桥失败')
  } finally {
    wxProbeBusy.value = false
  }
}

async function refreshWechatLogs() {
  if (!tauriDesktop) return
  wechatLogsLoading.value = true
  try {
    const lines = await getWechatLogs()
    wechatLogs.value = lines.slice(-80)
  } catch (e: unknown) {
    err.value = formatDesktopError(e, '读取微信采集日志失败')
  } finally {
    wechatLogsLoading.value = false
  }
}

async function toggleWechatLogs() {
  const nextOpen = !wechatLogsOpen.value
  wechatLogsOpen.value = nextOpen
  if (nextOpen && !wechatLogs.value.length) {
    await refreshWechatLogs()
  }
}

async function pollStatusSilently() {
  if (!tauriDesktop || pollInFlight || document.visibilityState !== 'visible') return
  pollInFlight = true
  const reqSeq = syncSeq
  try {
    const st = await getCollectorsStatus()
    if (st && reqSeq === syncSeq) status.value = st
  } catch {
    /* 后台轮询静默忽略瞬时异常，避免覆盖用户提示 */
  } finally {
    pollInFlight = false
  }
}

function onVisibilityChange() {
  if (document.visibilityState === 'visible') {
    void pollStatusSilently()
  }
}

function onKeydown(e: KeyboardEvent) {
  if (e.key === 'Escape') {
    if (editorOpen.value && !savingInstance.value) {
      closeEditor()
    } else if (wechatConfigOpen.value && !savingWechat.value) {
      closeWechatConfig()
    }
  }
}

onMounted(() => {
  window.addEventListener('keydown', onKeydown)
  void loadAll()
  if (tauriDesktop) {
    document.addEventListener('visibilitychange', onVisibilityChange)
    pollTimer = window.setInterval(() => {
      void pollStatusSilently()
    }, 5000)
  }
})

onUnmounted(() => {
  clearManualKeyState()
  window.removeEventListener('keydown', onKeydown)
  document.removeEventListener('visibilitychange', onVisibilityChange)
  if (pollTimer !== null) {
    window.clearInterval(pollTimer)
    pollTimer = null
  }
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
        当前处于普通网页浏览器中，无法管理本机通用 OneBot v11 连接实例或微信原生只读采集控制台。请在 FlashHub 桌面客户端中打开此页面。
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

      <!-- 仅面板配对设备无采集权限提示 -->
      <section
        v-if="tauriDesktop && hasToken && sessionCanCollect === false"
        role="status"
        aria-live="polite"
        class="glass space-y-2.5 border px-4 py-3.5"
        style="border-color: var(--warn-line); background: var(--warn-bg)"
      >
        <div class="flex flex-wrap items-start justify-between gap-3">
          <div class="min-w-0 flex-1 space-y-1">
            <h2 class="text-[13.5px] font-semibold" style="color: var(--warn)">
              当前配对设备仅限面板访问（未授权桌面采集）
            </h2>
            <p class="text-[12px] leading-5 dim">
              为防止手机 / 网页端获得消息采集权限，新配对设备默认不含采集授权。请用主令牌或已授权桌面端在「设置 → 设备与外观」中为本设备开启「允许采集」后点此刷新，或改用主令牌重新登录（也可在下方高级配置中填写独立采集令牌）。
            </p>
          </div>
          <div class="flex shrink-0 flex-wrap items-center gap-2">
            <RouterLink to="/admin/settings?tab=devices" class="btn min-h-[40px] shrink-0">
              <span>去设备设置</span>
              <ArrowUpRight class="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
            </RouterLink>
            <button
              type="button"
              class="btn btn-primary min-h-[40px] shrink-0"
              :disabled="loading"
              @click="loadAll"
            >
              <RefreshCw
                class="h-3.5 w-3.5 shrink-0"
                :class="{ 'animate-spin': loading }"
                aria-hidden="true"
              />
              <span>重新检查权限</span>
            </button>
          </div>
        </div>
      </section>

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
          to="/admin/settings?tab=bot"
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
                  服务端采集令牌（collector_token，选填）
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
                        : '留空默认使用当前桌面端登录身份'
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
              <p class="text-[11.5px] muted">
                选填 · 留空默认使用当前桌面端登录身份，无需手动填写；输入新值将覆盖为独立采集令牌。
              </p>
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
                to="/admin/settings?tab=bot"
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

        <!-- 微信 4.2.x 原生只读采集控制台 -->
        <section v-if="status" class="glass space-y-4 px-4 py-4" aria-labelledby="wechat-console-title">
          <!-- 顶部状态与一键操作栏 -->
          <div class="flex flex-wrap items-start justify-between gap-3">
            <div class="min-w-0 space-y-1.5">
              <div class="flex flex-wrap items-center gap-2">
                <Wifi class="h-4 w-4 shrink-0 opacity-80" aria-hidden="true" />
                <h2 id="wechat-console-title" class="text-[15px] font-semibold">
                  微信采集控制台
                </h2>
                <span :class="wechatStatus.mode === 'native' ? 'badge badge-ok' : 'badge badge-alt'">
                  {{ wechatStatus.mode === 'native' ? '4.2.x 原生只读增量' : 'wx-bridge 桥接' }}
                </span>
                <span :class="wechatStatus.running ? 'badge badge-ok' : 'badge'">
                  {{ wechatStatus.running ? '运行中' : '已停止' }}
                </span>
                <span v-if="!wechatStatus.enabled" class="badge">未启用</span>
                <span v-if="wechatStatus.mode === 'wx-bridge'" :class="wechatStatus.reachable ? 'badge badge-ok' : 'badge badge-warn'">
                  {{ wechatStatus.reachable ? 'Bridge 已连通' : 'Bridge 未连通' }}
                </span>
                <span
                  v-if="wechatStatus.mode === 'native' && wechatStatus.configured"
                  :class="wechatStatus.auth_mode === 'custom_token' ? 'badge badge-alt' : 'badge badge-ok'"
                >
                  {{ wechatStatus.auth_mode === 'custom_token' ? '独立令牌' : '已关联登录身份' }}
                </span>
                <span v-else-if="!wechatStatus.configured" class="badge">
                  待关联登录身份
                </span>
              </div>

              <!-- 微信客户端检测 + 密钥来源 -->
              <div class="flex flex-wrap items-center gap-x-4 gap-y-1 text-[12px]">
                <span class="inline-flex items-center gap-1.5">
                  <span
                    class="inline-block h-2 w-2 shrink-0 rounded-full"
                    :style="{
                      background: wechatStatus.wechat_running ? 'var(--ok)' : 'var(--fg-mute)',
                    }"
                    aria-hidden="true"
                  />
                  <span :class="wechatStatus.wechat_running ? 'dim' : 'muted'">
                    <template v-if="wechatStatus.wechat_running">
                      Weixin.exe 已运行<template v-if="formatWechatVersion(wechatStatus.wechat_version)">
                        · {{ formatWechatVersion(wechatStatus.wechat_version) }}
                      </template>
                    </template>
                    <template v-else>未检测到微信运行</template>
                  </span>
                </span>

                <span class="inline-flex items-center gap-1.5">
                  <KeyRound class="h-3.5 w-3.5 shrink-0 opacity-80" aria-hidden="true" />
                  <span class="muted">
                    密钥来源：<strong class="font-medium dim">{{ keySourceLabel(wechatStatus.key_source) }}</strong>
                  </span>
                </span>
              </div>
            </div>

            <!-- 操作按钮组 -->
            <div class="flex shrink-0 flex-wrap items-center gap-2">
              <button
                type="button"
                class="btn min-h-[40px]"
                :class="wechatStatus.running ? 'btn-danger' : 'btn-primary'"
                :disabled="wxToggleBusy"
                @click="onToggleWechat"
              >
                <Square v-if="wechatStatus.running" class="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
                <Play v-else class="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
                <span>
                  {{
                    wxToggleBusy
                      ? '处理中…'
                      : wechatStatus.running
                        ? '停止采集'
                        : '启动采集'
                  }}
                </span>
              </button>

              <button
                v-if="wechatStatus.mode === 'native'"
                type="button"
                class="btn min-h-[40px]"
                :disabled="wxScanBusy"
                @click="onRescanWechatKeys"
              >
                <ScanSearch class="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
                <span>{{ wxScanBusy ? '扫描中…' : '重新扫描密钥' }}</span>
              </button>

              <button
                v-if="wechatStatus.mode === 'native'"
                type="button"
                class="btn min-h-[40px]"
                :disabled="wxMediaBusy"
                @click="onCaptureWechatMediaKey"
              >
                <ImageIcon class="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
                <span>{{ wxMediaBusy ? '捕获中…' : '捕获图片密钥' }}</span>
              </button>

              <button
                v-if="wechatStatus.mode === 'wx-bridge' || wechatForm.mode === 'wx-bridge'"
                type="button"
                class="btn min-h-[40px]"
                :disabled="wxProbeBusy"
                @click="onProbeWechat"
              >
                <RefreshCw
                  class="h-3.5 w-3.5 shrink-0"
                  :class="{ 'animate-spin': wxProbeBusy }"
                  aria-hidden="true"
                />
                <span>{{ wxProbeBusy ? '检测中…' : '测试 Bridge 连通性' }}</span>
              </button>

              <button
                type="button"
                class="btn min-h-[40px]"
                :aria-expanded="wechatLogsOpen"
                aria-controls="wechat-logs-panel"
                @click="toggleWechatLogs"
              >
                <Terminal class="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
                <span>查看日志</span>
                <ChevronUp
                  v-if="wechatLogsOpen"
                  class="h-3.5 w-3.5 shrink-0 muted"
                  aria-hidden="true"
                />
                <ChevronDown v-else class="h-3.5 w-3.5 shrink-0 muted" aria-hidden="true" />
              </button>

              <button
                type="button"
                class="btn min-h-[40px]"
                :aria-expanded="wechatConfigOpen"
                aria-controls="wechat-config-panel"
                @click="toggleWechatConfig"
              >
                <SlidersHorizontal class="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
                <span>{{ wechatConfigOpen ? '收起配置' : '编辑配置' }}</span>
              </button>
            </div>
          </div>

          <!-- 5 项能力位徽标栏 -->
          <div class="space-y-1.5">
            <div class="text-[11.5px] muted">原生只读采集能力状态</div>
            <ul class="flex flex-wrap items-center gap-2" role="list">
              <li v-for="cap in wechatCapabilityItems" :key="cap.key">
                <span
                  :class="
                    cap.active
                      ? 'badge badge-ok inline-flex items-center gap-1'
                      : 'badge inline-flex items-center gap-1'
                  "
                >
                  <Check v-if="cap.active" class="h-3 w-3 shrink-0" aria-hidden="true" />
                  <span
                    v-else
                    class="inline-block h-1.5 w-1.5 shrink-0 rounded-full opacity-55"
                    style="background: var(--fg-mute)"
                    aria-hidden="true"
                  />
                  <span>{{ cap.label }}</span>
                  <span class="sr-only">{{ cap.active ? '：已就绪' : '：未就绪' }}</span>
                </span>
              </li>
            </ul>
          </div>

          <!-- 隐私与只读安全声明 -->
          <div
            class="flex items-start gap-2 rounded-xl border px-3.5 py-2.5 text-[12px] leading-5"
            style="border-color: var(--ok-line); background: var(--ok-bg); color: var(--ok)"
          >
            <ShieldCheck class="mt-0.5 h-4 w-4 shrink-0" aria-hidden="true" />
            <span>
              仅只读本地进程内存与加密数据库 WAL 增量，不注入、不修改微信、不发送消息；解密密钥仅驻留内存，绝不写明文盘。过滤与判定规则请在
              <RouterLink to="/admin/settings?tab=push" class="underline underline-offset-2">管理端</RouterLink>
              统一配置。
            </span>
          </div>

          <!-- 未关联登录身份温和提示 -->
          <div
            v-if="wechatStatus.mode === 'native' && !wechatStatus.configured"
            class="flex flex-wrap items-center justify-between gap-2.5 rounded-xl border border-[var(--line)] bg-[var(--field-bg)] px-3.5 py-2.5 text-[12px] dim"
          >
            <span class="min-w-0 flex-1 leading-5">
              请先登录服务器（或展开高级配置填写独立采集令牌）。
            </span>
            <button
              type="button"
              class="btn min-h-[38px] shrink-0"
              @click="openWechatConfigForToken()"
            >
              <KeyRound class="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
              <span>展开高级配置</span>
            </button>
          </div>

          <!-- 4 格实时队列与解密指标 -->
          <dl class="grid grid-cols-2 gap-2 sm:grid-cols-4">
            <div class="rounded-xl border border-[var(--line)] bg-[var(--field-bg)] px-3 py-2">
              <dt class="text-[11px] muted">已解密库数</dt>
              <dd class="mt-0.5 text-base font-semibold tabular-nums">
                {{ wechatStatus.decrypted_dbs }}
              </dd>
            </div>
            <div class="rounded-xl border border-[var(--line)] bg-[var(--field-bg)] px-3 py-2">
              <dt class="text-[11px] muted">队列待发</dt>
              <dd class="mt-0.5 text-base font-semibold tabular-nums">
                {{ wechatStatus.pending }}
              </dd>
            </div>
            <div class="rounded-xl border border-[var(--line)] bg-[var(--field-bg)] px-3 py-2">
              <dt class="text-[11px] muted">已转发</dt>
              <dd class="mt-0.5 text-base font-semibold tabular-nums" style="color: var(--ok)">
                {{ wechatStatus.forwarded }}
              </dd>
            </div>
            <div class="rounded-xl border border-[var(--line)] bg-[var(--field-bg)] px-3 py-2">
              <dt class="text-[11px] muted">死信队列</dt>
              <dd class="mt-0.5 text-base font-semibold tabular-nums" style="color: var(--danger)">
                {{ wechatStatus.dead }}
              </dd>
            </div>
          </dl>

          <!-- 检测到的账号、数据目录与心跳 -->
          <div class="grid gap-2 rounded-xl border border-[var(--line)] bg-[var(--field-bg)] px-3.5 py-2.5 text-[12px] sm:grid-cols-2">
            <div class="min-w-0">
              <span class="muted">检测账号：</span>
              <span class="font-mono dim">{{ wechatStatus.account || '尚未识别' }}</span>
            </div>
            <div class="min-w-0 truncate">
              <span class="muted">数据目录：</span>
              <span class="font-mono dim">{{ formatDataDir(wechatStatus.data_dir) }}</span>
            </div>
          </div>

          <div class="flex flex-wrap items-center justify-between gap-2 text-[11.5px] muted">
            <div class="flex flex-wrap items-center gap-x-4 gap-y-1">
              <span>
                最近心跳：{{
                  wechatStatus.last_heartbeat_at ? fmtTime(wechatStatus.last_heartbeat_at) : '尚未上报'
                }}
              </span>
              <span v-if="wechatStatus.last_checked_at">
                最近检测：{{ fmtTime(wechatStatus.last_checked_at) }}
              </span>
            </div>
            <span v-if="wechatStatus.failed > 0" style="color: var(--warn)">
              累计失败：{{ wechatStatus.failed }}
            </span>
          </div>

          <p
            v-if="wechatStatus.last_error"
            role="alert"
            class="rounded-xl border px-3 py-2 text-[12px]"
            style="color: var(--danger); border-color: var(--danger-line); background: var(--danger-bg)"
          >
            最近错误：{{ wechatStatus.last_error }}
          </p>

          <!-- 手动密钥降级面板（可折叠原生 disclosure） -->
          <details class="group rounded-xl border border-[var(--line)] bg-[var(--field-bg)] px-3.5 py-2.5">
            <summary class="flex cursor-pointer list-none items-center justify-between gap-2 text-[12.5px] font-medium dim select-none [&::-webkit-details-marker]:hidden">
              <span class="inline-flex items-center gap-2">
                <KeyRound class="h-3.5 w-3.5 shrink-0 opacity-80" aria-hidden="true" />
                <span>手动密钥降级验真（仅驻留内存，绝不落盘）</span>
              </span>
              <ChevronDown class="h-4 w-4 shrink-0 muted transition-transform duration-150 group-open:rotate-180" aria-hidden="true" />
            </summary>

            <form class="mt-3 space-y-2.5 border-t border-[var(--line)] pt-3" novalidate @submit.prevent="onApplyManualKey">
              <p
                v-if="manualKeyErr"
                role="alert"
                class="rounded-lg border px-3 py-2 text-[12px]"
                style="color: var(--danger); border-color: var(--danger-line); background: var(--danger-bg)"
              >
                {{ manualKeyErr }}
              </p>
              <div class="space-y-1">
                <label for="wechat-manual-key" class="block text-[12px] font-medium dim">
                  数据库解密密钥（支持 64 位 / 96 位 hex、<code>x'...'</code> 或 JSON 密钥映射）
                </label>
                <div class="flex flex-col gap-2 sm:flex-row">
                  <div class="flex flex-1 gap-2">
                    <input
                      id="wechat-manual-key"
                      v-model="manualKeyInput"
                      name="manual_key"
                      :type="showManualKey ? 'text' : 'password'"
                      class="field min-h-[44px] flex-1 font-mono text-[13px]"
                      placeholder="粘贴密钥后点击验真，提交后立即清空输入框"
                      autocomplete="off"
                      autocorrect="off"
                      autocapitalize="none"
                      spellcheck="false"
                      aria-describedby="wechat-manual-key-help"
                      :aria-invalid="manualKeyErr ? 'true' : undefined"
                      @input="manualKeyErr = ''"
                    />
                    <button
                      type="button"
                      class="btn min-h-[44px] shrink-0"
                      :aria-pressed="showManualKey ? 'true' : 'false'"
                      :aria-label="showManualKey ? '隐藏手动密钥' : '显示手动密钥'"
                      @click="showManualKey = !showManualKey"
                    >
                      <EyeOff v-if="showManualKey" class="h-4 w-4" aria-hidden="true" />
                      <Eye v-else class="h-4 w-4" aria-hidden="true" />
                    </button>
                  </div>
                  <button
                    type="submit"
                    class="btn btn-primary min-h-[44px] shrink-0"
                    :disabled="wxScanBusy"
                  >
                    <ScanSearch class="h-4 w-4 shrink-0" aria-hidden="true" />
                    <span>{{ wxScanBusy ? '验真中…' : '应用并验真密钥' }}</span>
                  </button>
                </div>
                <p id="wechat-manual-key-help" class="text-[11.5px] leading-5 muted">
                  自动内存扫描受系统权限或版本差异限制时，可临时粘贴密钥进行只读验真。点击提交后输入内容会立刻清空且仅存在于内存会话中，不会写入配置文件。
                </p>
              </div>
            </form>
          </details>

          <!-- 微信采集配置表单 -->
          <div
            v-if="wechatConfigOpen"
            id="wechat-config-panel"
            class="space-y-4 rounded-xl border border-[var(--line)] bg-[var(--field-bg)] p-4"
          >
            <div class="flex items-center justify-between gap-2 border-b border-[var(--line)] pb-3">
              <div>
                <h3
                  id="wechat-config-title"
                  ref="wechatConfigHeadingRef"
                  tabindex="-1"
                  class="text-[14px] font-semibold outline-none"
                >
                  编辑微信采集配置
                </h3>
                <p class="mt-0.5 text-[11.5px] muted">
                  本页控制本机微信采集启停、游标回填与接入凭据；消息过滤与通知判定归属管理端。
                </p>
              </div>
              <button
                type="button"
                class="btn min-h-[38px] shrink-0"
                :disabled="savingWechat"
                @click="closeWechatConfig"
              >
                <X class="h-4 w-4 shrink-0" aria-hidden="true" />
                <span>取消</span>
              </button>
            </div>

            <p
              v-if="wechatFormErr"
              role="alert"
              class="rounded-xl border px-3.5 py-2.5 text-[12.5px]"
              style="color: var(--danger); border-color: var(--danger-line); background: var(--danger-bg)"
            >
              {{ wechatFormErr }}
            </p>

            <form
              class="space-y-4"
              aria-labelledby="wechat-config-title"
              novalidate
              @submit.prevent="onSaveWechat"
            >
              <!-- 采集模式二选一 -->
              <fieldset class="space-y-2">
                <legend class="text-[12px] font-medium dim">采集模式</legend>
                <div class="grid gap-2.5 sm:grid-cols-2">
                  <label class="policy-option">
                    <input
                      v-model="wechatForm.mode"
                      type="radio"
                      name="wechat-mode"
                      value="native"
                      class="sr-only"
                      @change="wechatFormErr = ''"
                    />
                    <span class="flex items-center justify-between gap-2 text-[13px] font-medium">
                      <span>原生只读增量（推荐，支持微信 4.2.x）</span>
                      <Check
                        v-if="wechatForm.mode === 'native'"
                        class="h-4 w-4 shrink-0"
                        style="color: var(--accent)"
                        aria-hidden="true"
                      />
                    </span>
                    <span class="text-[11.5px] leading-4 muted">
                      只读本地内存密钥与 SQLCipher WAL 增量，不注入、不修改微信客户端
                    </span>
                  </label>

                  <label class="policy-option">
                    <input
                      v-model="wechatForm.mode"
                      type="radio"
                      name="wechat-mode"
                      value="wx-bridge"
                      class="sr-only"
                      @change="wechatFormErr = ''"
                    />
                    <span class="flex items-center justify-between gap-2 text-[13px] font-medium">
                      <span>外部 wx-bridge 桥接</span>
                      <Check
                        v-if="wechatForm.mode === 'wx-bridge'"
                        class="h-4 w-4 shrink-0"
                        style="color: var(--accent)"
                        aria-hidden="true"
                      />
                    </span>
                    <span class="text-[11.5px] leading-4 muted">
                      兼容用户自行部署的外部本地 wx-bridge HTTP 桥接服务
                    </span>
                  </label>
                </div>
              </fieldset>

              <!-- 4 项全开关控制 -->
              <div class="grid gap-2.5 sm:grid-cols-2">
                <label class="switch-row">
                  <span class="min-w-0">
                    <span class="block text-[13px] font-medium">启用微信采集</span>
                    <span class="block text-[11.5px] muted">默认关闭，需由用户显式开启</span>
                  </span>
                  <input
                    v-model="wechatForm.enabled"
                    name="wechat_enabled"
                    type="checkbox"
                    role="switch"
                    :aria-checked="wechatForm.enabled ? 'true' : 'false'"
                    class="fh-switch mt-0.5"
                  />
                </label>

                <label class="switch-row">
                  <span class="min-w-0">
                    <span class="block text-[13px] font-medium">随桌面端自动启动</span>
                    <span class="block text-[11.5px] muted">打开 FlashHub 桌面客户端时自动拉起采集</span>
                  </span>
                  <input
                    v-model="wechatForm.auto_start"
                    name="wechat_auto_start"
                    type="checkbox"
                    role="switch"
                    :aria-checked="wechatForm.auto_start ? 'true' : 'false'"
                    class="fh-switch mt-0.5"
                  />
                </label>

                <label class="switch-row">
                  <span class="min-w-0">
                    <span class="block text-[13px] font-medium">采集群聊消息</span>
                    <span class="block text-[11.5px] muted">捕获本地群聊新增文本与通知消息</span>
                  </span>
                  <input
                    v-model="wechatForm.include_groups"
                    name="wechat_include_groups"
                    type="checkbox"
                    role="switch"
                    :aria-checked="wechatForm.include_groups ? 'true' : 'false'"
                    class="fh-switch mt-0.5"
                  />
                </label>

                <label class="switch-row">
                  <span class="min-w-0">
                    <span class="block text-[13px] font-medium">采集私聊消息</span>
                    <span class="block text-[11.5px] muted">捕获本地私聊会话新增消息</span>
                  </span>
                  <input
                    v-model="wechatForm.include_private"
                    name="wechat_include_private"
                    type="checkbox"
                    role="switch"
                    :aria-checked="wechatForm.include_private ? 'true' : 'false'"
                    class="fh-switch mt-0.5"
                  />
                </label>
              </div>

              <!-- 参数区：回填窗口 -->
              <div class="space-y-1">
                <label for="wechat-backfill-hours" class="block text-[12px] font-medium dim">
                  首次回填窗口（小时，0–168）
                </label>
                <input
                  id="wechat-backfill-hours"
                  v-model="wechatBackfillInput"
                  name="backfill_hours"
                  type="text"
                  inputmode="numeric"
                  class="field min-h-[44px] font-mono text-[13px] sm:max-w-xs"
                  placeholder="24"
                  :aria-describedby="
                    wechatBackfillError
                      ? 'wechat-backfill-err wechat-backfill-help'
                      : 'wechat-backfill-help'
                  "
                  :aria-invalid="wechatBackfillError ? 'true' : undefined"
                  @input="wechatFormErr = ''"
                />
                <p
                  v-if="wechatBackfillError"
                  id="wechat-backfill-err"
                  role="alert"
                  class="text-[11.5px]"
                  style="color: var(--danger)"
                >
                  {{ wechatBackfillError }}
                </p>
                <p id="wechat-backfill-help" class="text-[11.5px] leading-4 muted">
                  仅用于首次启动初始化游标，避免一次性导入海量历史记录（默认 24 小时，填 0 表示仅从启动时刻起采集）。
                </p>
              </div>

              <!-- wx-bridge 地址（仅桥接模式显示） -->
              <div v-if="wechatForm.mode === 'wx-bridge'" class="space-y-1">
                <label for="wechat-bridge-url" class="block text-[12px] font-medium dim">
                  wx-bridge 服务地址 <span style="color: var(--danger)">*</span>
                </label>
                <input
                  id="wechat-bridge-url"
                  v-model="wechatForm.bridge_url"
                  name="bridge_url"
                  type="url"
                  required
                  class="field min-h-[44px] font-mono text-[13px]"
                  placeholder="http://127.0.0.1:9000"
                  autocorrect="off"
                  autocapitalize="none"
                  spellcheck="false"
                  @input="wechatFormErr = ''"
                />
                <p class="text-[11.5px] muted">
                  请填写以 <code>http://</code> 或 <code>https://</code> 开头的本机 wx-bridge 地址。
                </p>
              </div>

              <!-- 可选高级覆写（折叠） -->
              <details
                ref="wechatAdvancedDetailsRef"
                class="group rounded-xl border border-[var(--line)] px-3.5 py-2.5"
              >
                <summary class="flex cursor-pointer list-none items-center justify-between gap-2 text-[12px] font-medium dim select-none [&::-webkit-details-marker]:hidden">
                  <span>高级覆写：独立采集令牌、数据目录与会话白名单（选填，通常留空自动探测）</span>
                  <ChevronDown class="h-4 w-4 shrink-0 muted transition-transform duration-150 group-open:rotate-180" aria-hidden="true" />
                </summary>

                <div class="mt-3 space-y-3 border-t border-[var(--line)] pt-3">
                  <div class="space-y-1.5">
                    <label for="wechat-collector-token" class="block text-[12px] font-medium dim">
                      独立采集令牌（collector_token，选填）
                      <span
                        v-if="wechatForm.has_collector_token && !wechatForm.clear_collector_token"
                        class="badge badge-ok ml-1"
                      >
                        已配置 {{ wechatForm.collector_token_masked || '****' }}
                      </span>
                    </label>
                    <div class="flex gap-2">
                      <input
                        id="wechat-collector-token"
                        ref="wechatTokenInputRef"
                        v-model="wechatForm.collector_token"
                        name="wechat_collector_token"
                        :type="wechatShowCollectorToken ? 'text' : 'password'"
                        :disabled="wechatForm.clear_collector_token"
                        class="field min-h-[44px] flex-1 font-mono text-[13px] disabled:opacity-50"
                        :placeholder="
                          wechatForm.has_collector_token
                            ? '留空保留已保存的独立令牌'
                            : '留空默认自动使用当前桌面端登录身份'
                        "
                        autocomplete="off"
                        autocorrect="off"
                        autocapitalize="none"
                        spellcheck="false"
                        aria-describedby="wechat-collector-token-help"
                      />
                      <button
                        type="button"
                        class="btn min-h-[44px] shrink-0"
                        :aria-pressed="wechatShowCollectorToken ? 'true' : 'false'"
                        :aria-label="wechatShowCollectorToken ? '隐藏独立采集令牌' : '显示独立采集令牌'"
                        @click="wechatShowCollectorToken = !wechatShowCollectorToken"
                      >
                        <EyeOff v-if="wechatShowCollectorToken" class="h-4 w-4" aria-hidden="true" />
                        <Eye v-else class="h-4 w-4" aria-hidden="true" />
                      </button>
                    </div>
                    <label
                      v-if="wechatForm.has_collector_token"
                      class="inline-flex min-h-[32px] cursor-pointer items-center gap-2 text-[12px] muted"
                    >
                      <input
                        v-model="wechatForm.clear_collector_token"
                        type="checkbox"
                        class="h-4 w-4 accent-[var(--danger)]"
                      />
                      <span>清除独立令牌（恢复自动使用桌面端登录身份）</span>
                    </label>
                    <p id="wechat-collector-token-help" class="text-[11.5px] leading-4 muted">
                      默认自动使用当前桌面端登录身份上报到您的 FlashHub 服务器，无需填写；仅在需要独立鉴权凭据时可在此覆写。
                    </p>
                  </div>

                  <div class="grid gap-3 sm:grid-cols-2">
                    <div class="space-y-1">
                      <label for="wechat-data-dir" class="block text-[12px] font-medium dim">
                        自定义数据根目录（data_dir）
                      </label>
                      <input
                        id="wechat-data-dir"
                        v-model="wechatForm.data_dir"
                        name="data_dir"
                        type="text"
                        class="field min-h-[44px] font-mono text-[13px]"
                        placeholder="留空自动探测 xwechat_files 目录"
                        autocorrect="off"
                        autocapitalize="none"
                        spellcheck="false"
                      />
                    </div>
                    <div class="space-y-1">
                      <label for="wechat-account" class="block text-[12px] font-medium dim">
                        指定账号目录（account）
                      </label>
                      <input
                        id="wechat-account"
                        v-model="wechatForm.account"
                        name="account"
                        type="text"
                        class="field min-h-[44px] font-mono text-[13px]"
                        placeholder="留空自动选择活跃账号目录"
                        autocorrect="off"
                        autocapitalize="none"
                        spellcheck="false"
                      />
                    </div>
                  </div>

                  <div class="space-y-1">
                    <label for="wechat-allowed-chats" class="block text-[12px] font-medium dim">
                      本机会话白名单（allowed_chats，选填）
                    </label>
                    <textarea
                      id="wechat-allowed-chats"
                      v-model="wechatAllowedChatsText"
                      name="allowed_chats"
                      rows="3"
                      class="field font-mono text-[12.5px] leading-5"
                      placeholder="每行填写一个 wxid 或群 ID（例如 1234567890@chatroom），留空则由服务端来源审核控制"
                      autocorrect="off"
                      autocapitalize="none"
                      spellcheck="false"
                    />
                    <p class="text-[11.5px] muted">
                      每行一个 wxid / 群 ID；留空表示不做本机预过滤，统一由服务端来源审核与规则控制。
                    </p>
                  </div>
                </div>
              </details>

              <div class="flex flex-wrap justify-end gap-2 pt-1">
                <button
                  type="button"
                  class="btn min-h-[44px]"
                  :disabled="savingWechat"
                  @click="closeWechatConfig"
                >
                  取消
                </button>
                <button
                  type="submit"
                  class="btn btn-primary min-h-[44px]"
                  :disabled="savingWechat"
                >
                  <Save class="h-4 w-4 shrink-0" aria-hidden="true" />
                  <span>{{ savingWechat ? '保存中…' : '保存微信配置' }}</span>
                </button>
              </div>
            </form>
          </div>

          <!-- 脱敏运行日志抽屉 -->
          <div
            v-if="wechatLogsOpen"
            id="wechat-logs-panel"
            class="border-t border-[var(--line)] pt-3"
          >
            <div class="mb-2 flex items-center justify-between gap-2">
              <span id="wechat-logs-title" class="text-[12px] font-medium dim">
                微信采集运行日志（最近 80 条 · 已脱敏）
              </span>
              <button
                type="button"
                class="btn min-h-[36px] shrink-0"
                :disabled="wechatLogsLoading"
                @click="refreshWechatLogs"
              >
                <RefreshCw
                  class="h-3.5 w-3.5 shrink-0"
                  :class="{ 'animate-spin': wechatLogsLoading }"
                  aria-hidden="true"
                />
                <span>刷新日志</span>
              </button>
            </div>
            <pre
              v-if="wechatLogs.length"
              role="region"
              aria-labelledby="wechat-logs-title"
              tabindex="0"
              class="max-h-64 overflow-auto rounded-xl border border-[var(--line)] bg-[var(--field-bg)] p-3 font-mono text-[11.5px] leading-5 whitespace-pre-wrap break-all dim"
            ><code>{{ wechatLogs.join('\n') }}</code></pre>
            <p
              v-else
              class="rounded-xl border border-[var(--line)] bg-[var(--field-bg)] px-4 py-5 text-center text-[12px] muted"
            >
              {{ wechatLogsLoading ? '正在读取微信采集日志…' : '暂无微信采集运行日志' }}
            </p>
          </div>
        </section>
      </template>
    </template>
  </div>
</template>
