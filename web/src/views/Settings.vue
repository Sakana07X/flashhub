<script setup lang="ts">
import { computed, nextTick, onMounted, onUnmounted, ref, watch, type Component } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import {
  Bell,
  Check,
  CheckCircle2,
  ChevronDown,
  ChevronUp,
  Copy,
  Cpu,
  Download,
  ExternalLink,
  ListFilter,
  Monitor,
  Moon,
  PlugZap,
  Plus,
  RefreshCw,
  RotateCcw,
  Search as SearchIcon,
  Server,
  Smartphone,
  Sparkles,
  Sun,
  Trash2,
  X,
  XCircle,
} from 'lucide-vue-next'
import {
  SERVER_VERSION_EVENT,
  api,
  fmtTime,
  syncDesktopSessionWithServer,
  type ApiKeySource,
  type DeviceRow,
  type FilterMode,
  type LlmModelInfo,
  type LlmModelsResp,
  type PairCodeResp,
  type ServerUpdateStatus,
  type SettingsPatch,
  type SettingsResp,
  type UpdateMode,
} from '../api'
import { setTheme, themeState as theme, type Theme } from '../theme'

const DEFAULT_CATEGORIES = ['通知', '作业', '考试', '活动', '其他']
const CONTROL_CHAR_RE = /[\u0000-\u001f\u007f]/

type SettingsTab = 'model' | 'push' | 'devices' | 'system'

const SETTINGS_TABS: { key: SettingsTab; label: string; icon: Component }[] = [
  { key: 'model', label: '模型与分类', icon: Cpu },
  { key: 'push', label: '推送与过滤', icon: Bell },
  { key: 'devices', label: '设备与外观', icon: Smartphone },
  { key: 'system', label: '版本与系统', icon: Server },
]

function isLegacyBotTabQuery(raw: unknown): boolean {
  const val = Array.isArray(raw) ? raw[0] : raw
  return val === 'bot'
}

function parseSettingsTab(raw: unknown): SettingsTab {
  const val = Array.isArray(raw) ? raw[0] : raw
  if (val === 'model' || val === 'push' || val === 'devices' || val === 'system') {
    return val
  }
  return 'model'
}

const route = useRoute()
const router = useRouter()
const activeTab = ref<SettingsTab>(parseSettingsTab(route.query.tab))
const tabButtonRefs = ref<Record<string, HTMLButtonElement | null>>({})

const showMainSaveActions = computed(
  () => activeTab.value === 'model' || activeTab.value === 'push',
)

function setTabButtonRef(key: SettingsTab, el: unknown) {
  tabButtonRefs.value[key] = el instanceof HTMLButtonElement ? el : null
}

function selectTab(key: SettingsTab, focusBtn = false) {
  activeTab.value = key
  if (route.query.tab !== key) {
    void router.replace({ query: { ...route.query, tab: key } })
  }
  void nextTick(() => {
    const btn = tabButtonRefs.value[key]
    if (!btn) return
    btn.scrollIntoView({ block: 'nearest', inline: 'nearest' })
    if (focusBtn) btn.focus()
  })
}

function onTabKeydown(e: KeyboardEvent, index: number) {
  const total = SETTINGS_TABS.length
  let nextIndex: number | null = null
  if (e.key === 'ArrowRight') {
    nextIndex = (index + 1) % total
  } else if (e.key === 'ArrowLeft') {
    nextIndex = (index - 1 + total) % total
  } else if (e.key === 'Home') {
    nextIndex = 0
  } else if (e.key === 'End') {
    nextIndex = total - 1
  }
  if (nextIndex !== null) {
    e.preventDefault()
    selectTab(SETTINGS_TABS[nextIndex].key, true)
  }
}

function normalizeInvalidTabQuery() {
  const raw = route.query.tab
  if (raw === undefined) return
  if (isLegacyBotTabQuery(raw)) {
    void router.replace('/admin/bot')
    return
  }
  const parsed = parseSettingsTab(raw)
  const rawSingle = Array.isArray(raw) ? raw[0] : raw
  if (rawSingle !== parsed) {
    void router.replace({ query: { ...route.query, tab: parsed } })
  }
}

watch(
  () => route.query.tab,
  (raw) => {
    if (isLegacyBotTabQuery(raw)) {
      void router.replace('/admin/bot')
      return
    }
    const next = parseSettingsTab(raw)
    if (next !== activeTab.value) {
      activeTab.value = next
    }
    normalizeInvalidTabQuery()
  },
)

const loading = ref(true)
const saving = ref(false)
const err = ref('')
const msg = ref('')
const warn = ref('')
const info = ref<SettingsResp | null>(null)
const editable = ref<Record<string, string>>({})

const apiKeySource = computed<ApiKeySource>(() => {
  const src = info.value?.api_key_source
  if (src === 'panel' || src === 'file' || src === 'none') return src
  return info.value?.api_key_set ? 'panel' : 'none'
})

const form = ref({
  llm_base_url: '',
  llm_text_model: '',
  llm_vision_model: '',
  llm_api_key: '',
  push_max_per_minute: 6,
  quietText: '',
  push_important_threshold: 0.6,
  filter_mode: 'smart' as FilterMode,
  filter_min_length: 4,
  keywordsText: '',
})

const filterModeOptions: { value: FilterMode; label: string }[] = [
  { value: 'smart', label: '智能放行（推荐）' },
  { value: 'strict', label: '严格关键词' },
]

function llmErrorHint(errMsg: string): string {
  const raw = (errMsg || '').toLowerCase()
  if (
    raw.includes('401') ||
    raw.includes('unauthorized') ||
    raw.includes('invalid credential') ||
    raw.includes('authentication_error') ||
    raw.includes('invalid_api_key') ||
    raw.includes('incorrect api key')
  ) {
    return '提示：API Key 无效、已吊销或已轮换，请核对后重新填入有效密钥并保存。'
  }
  if (
    raw.includes('404') ||
    raw.includes('model_not_found') ||
    raw.includes('does not exist') ||
    raw.includes('not found')
  ) {
    return '提示：模型名称或接口路径不存在，请点击「获取模型列表」核对可用模型 ID。'
  }
  if (
    raw.includes('429') ||
    raw.includes('rate limit') ||
    raw.includes('quota') ||
    raw.includes('insufficient')
  ) {
    return '提示：触发上游限流或额度不足，请稍后重试或检查账户余额。'
  }
  if (
    raw.includes('400') ||
    raw.includes('403') ||
    raw.includes('forbidden') ||
    raw.includes('unsupported') ||
    raw.includes('missingsessionid') ||
    raw.includes('x-opencode-session') ||
    raw.includes('session_id') ||
    raw.includes('session id')
  ) {
    return '提示：请求头、会话标识或参数被上游拒绝，请确认端点兼容性或更换通用 OpenAI 兼容接口地址。'
  }
  return '提示：请检查服务端出网连通性、接口地址与模型名称配置。'
}

const categories = ref<string[]>([...DEFAULT_CATEGORIES])
const newCategory = ref('')
const categoryErr = ref('')
const savingCategories = ref(false)

const MAX_CATEGORY_COUNT = 20
const MAX_CATEGORY_LENGTH = 16

function addCategories() {
  categoryErr.value = ''
  const parts = newCategory.value
    .split(/[,，\n]/)
    .map((s) => s.trim())
    .filter(Boolean)
  if (!parts.length) return

  for (const p of parts) {
    if (CONTROL_CHAR_RE.test(p)) {
      categoryErr.value = `分类「${p}」包含非法控制字符`
      return
    }
    if (Array.from(p).length > MAX_CATEGORY_LENGTH) {
      categoryErr.value = `分类「${p}」超过 ${MAX_CATEGORY_LENGTH} 个字符上限`
      return
    }
  }

  const next = [...categories.value]
  for (const p of parts) {
    if (!next.includes(p)) {
      if (next.length >= MAX_CATEGORY_COUNT) {
        categoryErr.value = `分类总数不能超过 ${MAX_CATEGORY_COUNT} 项`
        return
      }
      next.push(p)
    }
  }
  categories.value = next
  newCategory.value = ''
}

function removeCategory(cat: string) {
  categoryErr.value = ''
  if (categories.value.length <= 1) return
  categories.value = categories.value.filter((c) => c !== cat)
}

async function resetDefaultCategories() {
  savingCategories.value = true
  categoryErr.value = ''
  err.value = ''
  msg.value = ''
  warn.value = ''
  try {
    const r: any = await api.saveSettings({ llm_categories: [] })
    editable.value = r.editable || editable.value
    const d: any = await api.settings()
    info.value = d
    editable.value = d.editable || editable.value
    if (Array.isArray(d.categories) && d.categories.length > 0) {
      categories.value = d.categories.filter(
        (c: unknown): c is string => typeof c === 'string' && c.trim().length > 0,
      )
    } else {
      categories.value = [...DEFAULT_CATEGORIES]
    }
    msg.value = '已恢复默认 5 类并即时生效'
  } catch (e: any) {
    err.value = e?.message || '恢复默认分类失败'
  } finally {
    savingCategories.value = false
  }
}

async function saveCategoriesOnly() {
  if (!categories.value.length) return
  savingCategories.value = true
  err.value = ''
  msg.value = ''
  warn.value = ''
  try {
    const r: any = await api.saveSettings({ llm_categories: categories.value })
    editable.value = r.editable || editable.value
    msg.value = '信息分类维度已保存并即时生效'
    if (r.warning) warn.value = r.warning
  } catch (e: any) {
    err.value = e?.message || '保存分类维度失败'
  } finally {
    savingCategories.value = false
  }
}

const appearances: { value: Theme; label: string; icon: Component }[] = [
  { value: 'system', label: '跟随系统', icon: Monitor },
  { value: 'light', label: '浅色', icon: Sun },
  { value: 'dark', label: '深色', icon: Moon },
]

async function load() {
  loading.value = true
  err.value = ''
  try {
    const d: any = await api.settings()
    info.value = d
    editable.value = d.editable || {}
    // 输入框留空表示不修改，当前值见下方提示
    form.value.llm_base_url = d.llm?.base_url || ''
    form.value.llm_text_model = d.llm?.text_model || ''
    form.value.llm_vision_model = d.llm?.vision_model || ''
    form.value.llm_api_key = ''
    form.value.push_max_per_minute = d.push?.max_per_minute ?? 6
    form.value.quietText = (d.push?.quiet_hours || []).join('\n')
    form.value.push_important_threshold = d.push?.important_threshold ?? 0.6
    form.value.filter_mode = d.filter?.mode === 'strict' ? 'strict' : 'smart'
    form.value.filter_min_length = d.filter?.min_length ?? 4
    form.value.keywordsText = (d.filter?.keywords || []).join(', ')
    if (Array.isArray(d.categories) && d.categories.length > 0) {
      categories.value = d.categories.filter((c: unknown): c is string => typeof c === 'string' && c.trim().length > 0)
    } else {
      categories.value = [...DEFAULT_CATEGORIES]
    }
  } catch (e: any) {
    err.value = e?.message || '加载失败'
  } finally {
    loading.value = false
  }
}

async function save() {
  saving.value = true
  err.value = ''
  msg.value = ''
  warn.value = ''
  try {
    const body: SettingsPatch = {
      llm_base_url: form.value.llm_base_url.trim(),
      llm_text_model: form.value.llm_text_model.trim(),
      llm_vision_model: form.value.llm_vision_model.trim(),
      push_max_per_minute: Number(form.value.push_max_per_minute) || 1,
      push_quiet_hours: form.value.quietText
        .split(/[\n,，]/)
        .map((s) => s.trim())
        .filter(Boolean),
      push_important_threshold: Number(form.value.push_important_threshold),
      filter_mode: form.value.filter_mode,
      filter_min_length: Number(form.value.filter_min_length) || 0,
      filter_keywords: form.value.keywordsText
        .split(/[,，\n]/)
        .map((s) => s.trim())
        .filter(Boolean),
      llm_categories: categories.value.length ? categories.value : [...DEFAULT_CATEGORIES],
    }
    if (form.value.llm_api_key.trim()) body.llm_api_key = form.value.llm_api_key.trim()
    const r: any = await api.saveSettings(body)
    editable.value = r.editable || {}
    msg.value = `已保存并即时生效：${(r.saved || []).length} 项`
    if (r.warning) warn.value = r.warning
    form.value.llm_api_key = ''
    const d: any = await api.settings()
    info.value = d
  } catch (e: any) {
    err.value = e?.message || '保存失败'
  } finally {
    saving.value = false
  }
}

async function clearKey() {
  const confirmText = info.value?.api_key_file_set
    ? '清除面板中保存的 API Key？清除后将回退到服务端配置文件中的密钥。'
    : '清除已保存的 API Key？清除后将停用大模型判定与问答，直到重新填写。'
  if (!window.confirm(confirmText)) return
  saving.value = true
  err.value = ''
  msg.value = ''
  warn.value = ''
  try {
    const r = await api.saveSettings({ llm_api_key: '' })
    editable.value = r.editable || {}
    const d = await api.settings()
    info.value = d
    editable.value = d.editable || editable.value
    const nextSource = r.api_key_source ?? d.api_key_source ?? (d.api_key_set ? 'panel' : 'none')
    msg.value =
      nextSource === 'file' ? 'API Key 已清除（已回退至服务端文件密钥）' : 'API Key 已清除'
  } catch (e: any) {
    err.value = e?.message || '清除失败'
  } finally {
    saving.value = false
  }
}

const testing = ref(false)
const testingLlm = ref(false)
const llmTestResult = ref<
  | { ok: true; model: string; latencyMs: number; replyPreview?: string }
  | { ok: false; error: string }
  | null
>(null)

type ModelCapFilter = 'all' | 'vision' | 'tools' | 'reasoning'

const loadingModels = ref(false)
let modelsReqSeq = 0
const modelsErr = ref('')
const fetchedModels = ref<LlmModelInfo[]>([])
const modelsMeta = ref<Pick<
  LlmModelsResp,
  'source_url' | 'provider' | 'opencode_compat' | 'total' | 'recommended'
> | null>(null)
const modelsFetchedForBaseUrl = ref('')
const modelsPanelOpen = ref(false)
const modelSearch = ref('')
const modelCapFilter = ref<ModelCapFilter>('all')
const includeNonChat = ref(false)
const expandedModelIds = ref<Record<string, boolean>>({})

const MODEL_CAP_FILTERS: { value: ModelCapFilter; label: string }[] = [
  { value: 'all', label: '全部对话' },
  { value: 'vision', label: '支持视觉' },
  { value: 'tools', label: '支持工具' },
  { value: 'reasoning', label: '支持推理' },
]

const isOpencodeCompatUrl = computed(() => {
  const raw = form.value.llm_base_url.trim()
  if (!raw) return false
  try {
    const candidate = /^[a-zA-Z][a-zA-Z\d+\-.]*:\/\//.test(raw) ? raw : `https://${raw}`
    const host = new URL(candidate).hostname.toLowerCase()
    return host === 'opencode.ai' || host.endsWith('.opencode.ai')
  } catch {
    return false
  }
})

const showOpencodeCompatBadge = computed(() => {
  if (typeof modelsMeta.value?.opencode_compat === 'boolean') {
    return modelsMeta.value.opencode_compat
  }
  return isOpencodeCompatUrl.value
})

watch(
  () => form.value.llm_base_url.trim(),
  (nextUrl) => {
    if (loadingModels.value) {
      modelsReqSeq += 1
      loadingModels.value = false
    }
    if (modelsMeta.value && nextUrl !== modelsFetchedForBaseUrl.value) {
      fetchedModels.value = []
      modelsMeta.value = null
      modelsErr.value = ''
      modelsPanelOpen.value = false
      expandedModelIds.value = {}
    } else if (modelsErr.value) {
      modelsErr.value = ''
    }
  },
)

function findFetchedModel(rawId: string): LlmModelInfo | null {
  const target = rawId.trim()
  if (!target || !fetchedModels.value.length) return null
  return (
    fetchedModels.value.find((m) => m.id === target) ??
    fetchedModels.value.find((m) => m.id.toLowerCase() === target.toLowerCase()) ??
    null
  )
}

const selectedTextModelInfo = computed(() => findFetchedModel(form.value.llm_text_model))
const selectedVisionModelInfo = computed(() => findFetchedModel(form.value.llm_vision_model))

const filteredModels = computed(() => {
  const q = modelSearch.value.trim().toLowerCase()
  return fetchedModels.value.filter((m) => {
    if (!includeNonChat.value && m.kind !== 'chat') return false
    if (modelCapFilter.value === 'vision' && m.capabilities.vision !== true) return false
    if (modelCapFilter.value === 'tools' && m.capabilities.tools !== true) return false
    if (modelCapFilter.value === 'reasoning' && m.capabilities.reasoning !== true) return false
    if (q) {
      const hay = `${m.id} ${m.name} ${m.description ?? ''} ${m.owned_by ?? ''}`.toLowerCase()
      if (!hay.includes(q)) return false
    }
    return true
  })
})

function formatTokenCount(n?: number | null): string {
  if (typeof n !== 'number' || !Number.isFinite(n) || n <= 0) return ''
  if (n >= 1_000_000) {
    const val = n / 1_000_000
    return `${Number.isInteger(val) ? val : val.toFixed(1)}M`
  }
  if (n >= 1_000) {
    const val = n / 1_000
    return `${val >= 100 || Number.isInteger(val) ? Math.round(val) : val.toFixed(1)}K`
  }
  return String(n)
}

async function fetchLlmModels() {
  if (loadingModels.value) return
  const seq = ++modelsReqSeq
  loadingModels.value = true
  modelsErr.value = ''
  const reqBaseUrl = form.value.llm_base_url.trim()
  try {
    const res = await api.listLlmModels({
      base_url: reqBaseUrl || undefined,
      api_key: form.value.llm_api_key.trim() || undefined,
    })
    if (seq !== modelsReqSeq || form.value.llm_base_url.trim() !== reqBaseUrl) return
    fetchedModels.value = Array.isArray(res.models) ? res.models : []
    modelsMeta.value = {
      source_url: res.source_url,
      provider: res.provider,
      opencode_compat: res.opencode_compat,
      total: res.total,
      recommended: res.recommended || {},
    }
    modelsFetchedForBaseUrl.value = reqBaseUrl
    modelsPanelOpen.value = true
  } catch (e: any) {
    if (seq !== modelsReqSeq || form.value.llm_base_url.trim() !== reqBaseUrl) return
    modelsErr.value = e?.message || '获取模型列表失败'
  } finally {
    if (seq === modelsReqSeq) {
      loadingModels.value = false
    }
  }
}

function applyRecommendedModels() {
  const rec = modelsMeta.value?.recommended
  if (!rec) return
  if (rec.text_model) form.value.llm_text_model = rec.text_model
  if (rec.vision_model) form.value.llm_vision_model = rec.vision_model
  msg.value = '已回填推荐模型，点击右上角「保存」后生效'
}

function selectAsTextModel(id: string) {
  form.value.llm_text_model = id
}

function selectAsVisionModel(id: string) {
  form.value.llm_vision_model = id
}

function toggleModelDetail(id: string) {
  expandedModelIds.value = {
    ...expandedModelIds.value,
    [id]: !expandedModelIds.value[id],
  }
}

async function testLlmConnectivity() {
  if (testingLlm.value) return
  testingLlm.value = true
  llmTestResult.value = null
  try {
    const res = await api.testLlm({
      base_url: form.value.llm_base_url.trim() || undefined,
      model: form.value.llm_text_model.trim() || undefined,
      api_key: form.value.llm_api_key.trim() || undefined,
    })
    llmTestResult.value = {
      ok: true,
      model: res.model,
      latencyMs: res.latency_ms,
      replyPreview: res.reply_preview,
    }
  } catch (e: any) {
    llmTestResult.value = {
      ok: false,
      error: e?.message || '模型连通性测试失败',
    }
  } finally {
    testingLlm.value = false
  }
}

async function testPush() {
  testing.value = true
  err.value = ''
  msg.value = ''
  try {
    await api.testPush()
    msg.value = '已入队：走一遍推送流水线，几秒后在「推送」页的发送记录里看结果'
  } catch (e: any) {
    err.value = e?.message || '测试推送失败'
  } finally {
    testing.value = false
  }
}

// ── 设备与配对 ────────────────────────────────────────────────────────────────
const pairName = ref('')
const pairCanCollect = ref(false)
const sessionCanCollect = ref(false)
const currentDeviceId = ref<string | null>(null)
const pairBusy = ref(false)
const pairInfo = ref<PairCodeResp | null>(null)
const pairDeadlineMs = ref(0)
const pairCopied = ref(false)
const nowMs = ref(Date.now())
let pairTimer: number | null = null
let copyResetTimer: number | null = null

const devices = ref<DeviceRow[]>([])
const devicesLoading = ref(true)
const deviceErr = ref('')
const deviceMsg = ref('')
const revokingId = ref('')
const updatingDeviceId = ref('')

const pairRemainingSec = computed(() => {
  if (!pairInfo.value || pairDeadlineMs.value <= 0) return 0
  return Math.max(0, Math.ceil((pairDeadlineMs.value - nowMs.value) / 1000))
})

const pairCountdownText = computed(() => {
  const sec = pairRemainingSec.value
  const mm = String(Math.floor(sec / 60)).padStart(2, '0')
  const ss = String(sec % 60).padStart(2, '0')
  return `${mm}:${ss}`
})

function stopPairTimer() {
  if (pairTimer !== null) {
    window.clearInterval(pairTimer)
    pairTimer = null
  }
}

function startPairTimer() {
  stopPairTimer()
  nowMs.value = Date.now()
  pairTimer = window.setInterval(() => {
    nowMs.value = Date.now()
    if (pairDeadlineMs.value <= nowMs.value) {
      stopPairTimer()
    }
  }, 1000)
}

async function generatePairCode() {
  pairBusy.value = true
  deviceErr.value = ''
  deviceMsg.value = ''
  pairCopied.value = false
  try {
    const allowCollect = sessionCanCollect.value && pairCanCollect.value
    const res = await api.createPairCode(pairName.value.trim() || undefined, allowCollect)
    pairInfo.value = res
    const ttlSec = Number.isFinite(res.ttl_sec) && res.ttl_sec > 0 ? res.ttl_sec : 0
    pairDeadlineMs.value = ttlSec > 0 ? Date.now() + ttlSec * 1000 : 0
    startPairTimer()
  } catch (e: any) {
    deviceErr.value = e?.message || '生成配对码失败'
  } finally {
    pairBusy.value = false
  }
}

async function copyPairCode() {
  const code = pairInfo.value?.code
  if (!code) return
  try {
    if (navigator.clipboard?.writeText) {
      await navigator.clipboard.writeText(code)
    } else {
      const ta = document.createElement('textarea')
      ta.value = code
      ta.style.position = 'fixed'
      ta.style.opacity = '0'
      document.body.appendChild(ta)
      ta.select()
      document.execCommand('copy')
      ta.remove()
    }
    pairCopied.value = true
    if (copyResetTimer !== null) window.clearTimeout(copyResetTimer)
    copyResetTimer = window.setTimeout(() => {
      pairCopied.value = false
      copyResetTimer = null
    }, 2000)
  } catch {
    deviceErr.value = '复制失败，请手动输入配对码'
  }
}

async function loadDevices() {
  devicesLoading.value = true
  deviceErr.value = ''
  try {
    const [devRes, statusRes] = await Promise.allSettled([api.devices(), api.status()])
    if (statusRes.status === 'fulfilled') {
      sessionCanCollect.value = statusRes.value.auth?.can_collect === true
      currentDeviceId.value = statusRes.value.auth?.device_id ?? null
      if (!sessionCanCollect.value) {
        pairCanCollect.value = false
      }
    }
    if (devRes.status === 'fulfilled') {
      devices.value = devRes.value.items || []
    } else {
      throw devRes.reason
    }
  } catch (e: any) {
    deviceErr.value = e?.message || '加载设备列表失败'
  } finally {
    devicesLoading.value = false
  }
}

async function toggleDeviceCollect(d: DeviceRow, nextAllowed: boolean) {
  if (updatingDeviceId.value || revokingId.value) return
  updatingDeviceId.value = d.id
  deviceErr.value = ''
  deviceMsg.value = ''
  try {
    await api.updateDevice(d.id, { can_collect: nextAllowed })
    deviceMsg.value = nextAllowed
      ? `已允许设备「${d.name}」作为桌面采集端`
      : `已关闭设备「${d.name}」的桌面采集权限`
    await loadDevices()
    if (currentDeviceId.value && d.id === currentDeviceId.value) {
      await syncDesktopSessionWithServer()
    }
  } catch (e: any) {
    deviceErr.value = e?.message || '更新设备权限失败'
  } finally {
    updatingDeviceId.value = ''
  }
}

async function revokeDevice(d: DeviceRow) {
  if (
    !window.confirm(
      `确定吊销设备「${d.name}」？吊销后该设备令牌将立即失效；如为当前设备也会立刻退出登录。`,
    )
  ) {
    return
  }
  revokingId.value = d.id
  deviceErr.value = ''
  deviceMsg.value = ''
  try {
    await api.revokeDevice(d.id)
    deviceMsg.value = `已吊销设备「${d.name}」`
    await loadDevices()
  } catch (e: any) {
    deviceErr.value = e?.message || '吊销失败'
  } finally {
    revokingId.value = ''
  }
}

// ── 服务端版本与更新 ──────────────────────────────────────────────────────────
const SERVER_UPDATE_INTERVALS = [
  { value: 6, label: '每 6 小时' },
  { value: 12, label: '每 12 小时' },
  { value: 24, label: '每天（24 小时）' },
  { value: 72, label: '每 3 天（72 小时）' },
  { value: 168, label: '每周（168 小时）' },
]

const serverUpdate = ref<ServerUpdateStatus | null>(null)
const serverUpdateLoading = ref(true)
const serverUpdateMode = ref<UpdateMode>('manual')
const serverUpdateInterval = ref<number>(24)
const savingServerUpdate = ref(false)
const checkingServerUpdate = ref(false)
const confirmApplyOpen = ref(false)
const applyingServerUpdate = ref(false)
const serverUpdateMsg = ref('')
const serverUpdateErr = ref('')
let healthPollTimer: number | null = null
let healthPollAbort: AbortController | null = null
let unmounted = false

const serverUpdateIntervalOptions = computed(() => {
  const current = serverUpdateInterval.value
  if (
    Number.isFinite(current) &&
    current > 0 &&
    !SERVER_UPDATE_INTERVALS.some((o) => o.value === current)
  ) {
    return [...SERVER_UPDATE_INTERVALS, { value: current, label: `每 ${current} 小时` }]
  }
  return SERVER_UPDATE_INTERVALS
})

const serverUpdateStateLabel = computed(() => {
  const s = serverUpdate.value?.state
  switch (s) {
    case 'checking':
      return '正在检查更新'
    case 'downloading':
      return '正在下载新版本'
    case 'applying':
      return '正在应用更新并重启'
    case 'failed':
      return '上次更新失败'
    default:
      return '空闲'
  }
})

function syncServerUpdate(st: ServerUpdateStatus) {
  serverUpdate.value = st
  serverUpdateMode.value = st.mode === 'auto' ? 'auto' : 'manual'
  if (typeof st.interval_hours === 'number' && st.interval_hours > 0) {
    serverUpdateInterval.value = st.interval_hours
  }
  serverUpdateErr.value = st.last_error || ''
}

function stopHealthPoll() {
  if (healthPollTimer !== null) {
    window.clearInterval(healthPollTimer)
    healthPollTimer = null
  }
  if (healthPollAbort) {
    healthPollAbort.abort()
    healthPollAbort = null
  }
}

async function loadServerUpdate() {
  serverUpdateLoading.value = true
  serverUpdateErr.value = ''
  try {
    const st = await api.serverUpdateStatus()
    syncServerUpdate(st)
  } catch (e: any) {
    serverUpdateErr.value = e?.message || '读取服务端更新状态失败'
  } finally {
    serverUpdateLoading.value = false
  }
}

async function onSaveServerUpdatePolicy() {
  savingServerUpdate.value = true
  serverUpdateErr.value = ''
  serverUpdateMsg.value = ''
  try {
    const st = await api.saveServerUpdateConfig({
      mode: serverUpdateMode.value,
      interval_hours: Number(serverUpdateInterval.value) || 24,
    })
    syncServerUpdate(st)
    serverUpdateMsg.value = '服务端更新策略已保存'
  } catch (e: any) {
    serverUpdateErr.value = e?.message || '保存更新策略失败'
  } finally {
    savingServerUpdate.value = false
  }
}

async function onCheckServerUpdate() {
  checkingServerUpdate.value = true
  serverUpdateErr.value = ''
  serverUpdateMsg.value = ''
  confirmApplyOpen.value = false
  try {
    const st = await api.checkServerUpdate()
    syncServerUpdate(st)
    if (!st.available && !st.last_error) {
      serverUpdateMsg.value = `服务端已是最新版本（v${st.current_version}）`
    }
  } catch (e: any) {
    serverUpdateErr.value = e?.message || '检查服务端更新失败'
  } finally {
    checkingServerUpdate.value = false
  }
}

function startHealthPolling(
  targetVersion: string | null,
  prevVersion: string,
  alreadyDisconnected = false,
) {
  stopHealthPoll()
  let attempts = 0
  let sawRestart = alreadyDisconnected
  const maxAttempts = 48

  healthPollTimer = window.setInterval(async () => {
    if (unmounted) {
      stopHealthPoll()
      return
    }
    attempts += 1
    if (attempts > maxAttempts) {
      stopHealthPoll()
      applyingServerUpdate.value = false
      serverUpdateErr.value = '等待服务端重启超时，请刷新页面确认当前版本'
      return
    }
    if (healthPollAbort) {
      healthPollAbort.abort()
    }
    const controller = new AbortController()
    healthPollAbort = controller
    try {
      const h = await api.health(controller.signal)
      if (unmounted || controller.signal.aborted) return
      const liveVer = h?.version || ''
      const versionChanged = Boolean(
        (targetVersion && liveVer === targetVersion) ||
          (liveVer && prevVersion && liveVer !== prevVersion),
      )
      if (versionChanged || (sawRestart && h?.ok !== false)) {
        stopHealthPoll()
        applyingServerUpdate.value = false
        window.dispatchEvent(new CustomEvent(SERVER_VERSION_EVENT, { detail: { version: liveVer } }))
        try {
          const st = await api.serverUpdateStatus()
          if (unmounted) return
          syncServerUpdate(st)
          if (st.last_result && !st.last_result.ok) {
            serverUpdateErr.value = `升级未生效（已自动回滚）：${st.last_result.error || '未知原因'}`
          } else {
            serverUpdateMsg.value = `服务端已重启恢复，当前版本 v${st.current_version}`
          }
        } catch {
          if (unmounted) return
          serverUpdateMsg.value = liveVer
            ? `服务端已更新至 v${liveVer}`
            : '服务端已重启恢复'
        }
      }
    } catch (e: any) {
      if (unmounted || e?.name === 'AbortError') return
      sawRestart = true
    }
  }, 2500)
}

async function onConfirmApplyServerUpdate() {
  if (applyingServerUpdate.value) return
  const targetVer = serverUpdate.value?.latest_version ?? null
  const prevVer = serverUpdate.value?.current_version ?? ''
  confirmApplyOpen.value = false
  applyingServerUpdate.value = true
  serverUpdateErr.value = ''
  serverUpdateMsg.value = ''
  try {
    const st = await api.applyServerUpdate()
    syncServerUpdate(st)
    startHealthPolling(targetVer, prevVer, false)
  } catch (e: any) {
    // 服务端立即重启时请求可能断开，仍启动健康轮询确认恢复
    if (e instanceof TypeError) {
      startHealthPolling(targetVer, prevVer, true)
    } else {
      applyingServerUpdate.value = false
      serverUpdateErr.value = e?.message || '触发服务端升级失败'
    }
  }
}

onMounted(() => {
  if (isLegacyBotTabQuery(route.query.tab)) {
    void router.replace('/admin/bot')
    return
  }
  normalizeInvalidTabQuery()
  void load()
  void loadDevices()
  void loadServerUpdate()
})

onUnmounted(() => {
  unmounted = true
  stopPairTimer()
  stopHealthPoll()
  if (copyResetTimer !== null) {
    window.clearTimeout(copyResetTimer)
    copyResetTimer = null
  }
})
</script>

<template>
  <div class="mx-auto max-w-3xl space-y-3 stagger">
    <header class="flex flex-wrap items-center justify-between gap-3">
      <div class="min-w-0">
        <h1 class="text-xl font-semibold tracking-tight">设置</h1>
        <p class="text-[12px] muted">面板里改的值存数据库，保存即生效，不必重启服务</p>
      </div>
      <div v-if="showMainSaveActions" class="flex shrink-0 items-center gap-2">
        <button type="button" class="btn" :disabled="testing" @click="testPush">
          {{ testing ? '发送中…' : '测试推送' }}
        </button>
        <button type="button" class="btn btn-primary" :disabled="saving || loading" @click="save">
          {{ saving ? '保存中…' : '保存' }}
        </button>
      </div>
    </header>

    <!-- 分组页签栏 -->
    <div role="tablist" aria-label="设置分组" class="tab-list-scroll">
      <button
        v-for="(tab, idx) in SETTINGS_TABS"
        :id="`settings-tab-${tab.key}`"
        :key="tab.key"
        :ref="(el) => setTabButtonRef(tab.key, el)"
        type="button"
        role="tab"
        class="tab-btn"
        :aria-selected="activeTab === tab.key ? 'true' : 'false'"
        :aria-controls="`settings-panel-${tab.key}`"
        :tabindex="activeTab === tab.key ? 0 : -1"
        @click="selectTab(tab.key)"
        @keydown="onTabKeydown($event, idx)"
      >
        <component :is="tab.icon" class="h-4 w-4 shrink-0 opacity-80" aria-hidden="true" />
        <span>{{ tab.label }}</span>
        <span
          v-if="tab.key === 'system' && serverUpdate?.available"
          class="inline-block h-2 w-2 shrink-0 rounded-full"
          style="background: var(--ok)"
          aria-hidden="true"
        />
        <span v-if="tab.key === 'system' && serverUpdate?.available" class="sr-only">
          （有新版本）
        </span>
      </button>
    </div>

    <p v-if="err" role="alert" class="glass px-4 py-3 text-[13px]" style="color: var(--danger)">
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
    <p v-if="warn" role="status" class="glass px-4 py-3 text-[13px]" style="color: var(--warn)">
      {{ warn }}
    </p>

    <!-- 页签 1：模型与分类 -->
    <div
      id="settings-panel-model"
      role="tabpanel"
      aria-labelledby="settings-tab-model"
      :hidden="activeTab !== 'model'"
      class="space-y-3"
    >
      <div v-if="loading" class="glass px-4 py-8 text-center text-[12px] muted">加载中…</div>
      <template v-else>
        <section class="glass space-y-3 px-4 py-4">
          <div class="flex flex-wrap items-start justify-between gap-2">
            <div class="min-w-0 flex-1">
              <h2 class="flex flex-wrap items-center gap-2 text-[13px] font-medium">
                <span>模型</span>
                <span v-if="info?.llm?.enabled" class="badge badge-ok">已启用</span>
                <span v-else class="badge badge-warn">未启用</span>
                <span
                  v-if="showOpencodeCompatBadge"
                  class="badge badge-ok"
                  title="已自动识别 OpenCode Go 兼容端点，无需手工配置额外请求头即可直接连通"
                >
                  OpenCode Go 兼容 · 自动附带会话 ID
                </span>
              </h2>
              <p class="mt-0.5 text-[11px] muted">
                全站唯一的大模型接口与密钥配置入口（同时用于重要消息判定、自动归类与机器人智能问答），保存后即时生效
              </p>
            </div>
            <div class="flex shrink-0 flex-wrap items-center gap-2">
              <button
                type="button"
                class="btn min-h-[44px] sm:min-h-[38px] shrink-0"
                :disabled="loadingModels || loading"
                @click="fetchLlmModels"
              >
                <ListFilter class="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
                <span>{{ loadingModels ? '获取中…' : '获取模型列表' }}</span>
              </button>
              <button
                type="button"
                class="btn min-h-[44px] sm:min-h-[38px] shrink-0"
                :disabled="testingLlm || loading"
                @click="testLlmConnectivity"
              >
                <PlugZap class="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
                <span>{{ testingLlm ? '测试中…' : '测试连通性' }}</span>
              </button>
            </div>
          </div>
          <label class="block">
            <span class="text-[11px] muted">接口地址 base_url</span>
            <input v-model="form.llm_base_url" class="field mt-1" placeholder="https://api.example.com/v1" />
          </label>
          <div class="grid gap-3 md:grid-cols-2">
            <div class="space-y-1.5">
              <label class="block">
                <span class="text-[11px] muted">文本模型</span>
                <input v-model="form.llm_text_model" class="field mt-1" placeholder="deepseek-chat" />
              </label>
              <div
                v-if="selectedTextModelInfo"
                role="group"
                class="flex flex-wrap items-center gap-1.5 text-[11px]"
                aria-label="当前文本模型能力"
              >
                <span v-if="selectedTextModelInfo.capabilities.vision === true" class="badge badge-ok">
                  视觉
                </span>
                <span v-if="selectedTextModelInfo.capabilities.tools === true" class="badge badge-alt">
                  工具
                </span>
                <span v-if="selectedTextModelInfo.capabilities.reasoning === true" class="badge badge-accent">
                  推理
                </span>
                <span v-if="selectedTextModelInfo.capabilities.structured_output === true" class="badge">
                  结构化
                </span>
                <span v-if="formatTokenCount(selectedTextModelInfo.context_limit)" class="badge tabular-nums">
                  上下文 {{ formatTokenCount(selectedTextModelInfo.context_limit) }}
                </span>
                <span v-if="formatTokenCount(selectedTextModelInfo.output_limit)" class="badge tabular-nums">
                  输出 {{ formatTokenCount(selectedTextModelInfo.output_limit) }}
                </span>
                <span class="muted">
                  {{
                    selectedTextModelInfo.capabilities.source === 'inferred'
                      ? '能力按名称推断'
                      : '端点元数据'
                  }}
                </span>
              </div>
            </div>
            <div class="space-y-1.5">
              <label class="block">
                <span class="text-[11px] muted">识图模型（可空）</span>
                <input v-model="form.llm_vision_model" class="field mt-1" placeholder="留空表示不用识图" />
              </label>
              <div
                v-if="selectedVisionModelInfo"
                role="group"
                class="flex flex-wrap items-center gap-1.5 text-[11px]"
                aria-label="当前视觉模型能力"
              >
                <span v-if="selectedVisionModelInfo.capabilities.vision === true" class="badge badge-ok">
                  视觉
                </span>
                <span
                  v-else-if="selectedVisionModelInfo.capabilities.vision === false"
                  class="badge badge-warn"
                >
                  该模型未声明图像输入能力
                </span>
                <span v-if="selectedVisionModelInfo.capabilities.tools === true" class="badge badge-alt">
                  工具
                </span>
                <span v-if="selectedVisionModelInfo.capabilities.reasoning === true" class="badge badge-accent">
                  推理
                </span>
                <span v-if="selectedVisionModelInfo.capabilities.structured_output === true" class="badge">
                  结构化
                </span>
                <span v-if="formatTokenCount(selectedVisionModelInfo.context_limit)" class="badge tabular-nums">
                  上下文 {{ formatTokenCount(selectedVisionModelInfo.context_limit) }}
                </span>
                <span v-if="formatTokenCount(selectedVisionModelInfo.output_limit)" class="badge tabular-nums">
                  输出 {{ formatTokenCount(selectedVisionModelInfo.output_limit) }}
                </span>
                <span class="muted">
                  {{
                    selectedVisionModelInfo.capabilities.source === 'inferred'
                      ? '能力按名称推断'
                      : '端点元数据'
                  }}
                </span>
              </div>
            </div>
          </div>
          <div class="block">
            <label for="llm-api-key" class="block text-[11px] muted">
              API Key
              <span v-if="apiKeySource === 'panel'" class="badge badge-ok ml-1">已配置</span>
              <span v-else-if="apiKeySource === 'file'" class="badge badge-ok ml-1">来自服务端文件</span>
              <span v-else class="badge ml-1">未配置</span>
            </label>
            <div class="mt-1 flex gap-2">
              <input
                id="llm-api-key"
                v-model="form.llm_api_key"
                type="password"
                autocomplete="off"
                autocapitalize="none"
                spellcheck="false"
                class="field flex-1"
                :placeholder="apiKeySource === 'none' ? '填入 API Key（如 sk-...）' : '留空表示不修改'"
                :aria-describedby="apiKeySource === 'file' ? 'llm-api-key-help' : undefined"
              />
              <button
                v-if="apiKeySource === 'panel'"
                type="button"
                class="btn"
                :disabled="saving"
                @click="clearKey"
              >
                清除
              </button>
            </div>
            <p v-if="apiKeySource === 'file'" id="llm-api-key-help" class="mt-1 text-[11px] muted">
              当前密钥来自服务端配置文件；在此填入新密钥并保存即可直接覆盖，无需改服务器文件
            </p>
          </div>

          <div
            v-if="modelsErr"
            role="alert"
            class="rounded-xl border px-3.5 py-2.5 text-[12.5px]"
            style="border-color: var(--danger-line); background: var(--danger-bg)"
          >
            <p class="break-all font-mono text-[12px] font-medium" style="color: var(--danger)">
              {{ modelsErr }}
            </p>
            <p v-if="llmErrorHint(modelsErr)" class="mt-1.5 text-[11.5px] leading-5 muted">
              {{ llmErrorHint(modelsErr) }}
            </p>
          </div>

          <!-- 可检索模型目录与能力查询面板 -->
          <div
            v-if="modelsMeta"
            class="space-y-3 rounded-xl border border-[var(--line)] bg-[var(--field-bg)] p-3"
          >
            <div class="flex flex-wrap items-center justify-between gap-2">
              <div class="flex flex-wrap items-center gap-2 text-[12px]">
                <span class="font-medium">模型目录</span>
                <span class="badge tabular-nums">{{ modelsMeta.total }} 个模型</span>
                <span v-if="modelsMeta.provider" class="badge font-mono">{{ modelsMeta.provider }}</span>
              </div>
              <div class="flex shrink-0 items-center gap-1.5">
                <button
                  type="button"
                  class="btn min-h-[36px] px-2.5 text-[12px]"
                  :disabled="loadingModels"
                  @click="fetchLlmModels"
                >
                  <RefreshCw
                    class="h-3.5 w-3.5 shrink-0"
                    :class="{ 'animate-spin': loadingModels }"
                    aria-hidden="true"
                  />
                  <span>刷新</span>
                </button>
                <button
                  type="button"
                  class="btn min-h-[36px] px-2.5 text-[12px]"
                  :aria-expanded="modelsPanelOpen"
                  @click="modelsPanelOpen = !modelsPanelOpen"
                >
                  <ChevronUp v-if="modelsPanelOpen" class="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
                  <ChevronDown v-else class="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
                  <span>{{ modelsPanelOpen ? '收起' : '展开' }}</span>
                </button>
              </div>
            </div>

            <template v-if="modelsPanelOpen">
              <!-- 智能推荐栏 -->
              <div
                v-if="modelsMeta.recommended.text_model || modelsMeta.recommended.vision_model"
                class="flex flex-wrap items-center justify-between gap-2 rounded-xl border px-3 py-2.5 text-[12px]"
                style="border-color: color-mix(in oklab, var(--accent) 40%, transparent); background: var(--accent-soft)"
              >
                <div class="flex min-w-0 flex-1 flex-wrap items-center gap-x-3 gap-y-1">
                  <span class="inline-flex items-center gap-1.5 font-medium" style="color: var(--accent)">
                    <Sparkles class="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
                    <span>智能推荐</span>
                  </span>
                  <span v-if="modelsMeta.recommended.text_model" class="dim">
                    文本：<code class="font-mono font-medium">{{ modelsMeta.recommended.text_model }}</code>
                  </span>
                  <span v-if="modelsMeta.recommended.vision_model" class="dim">
                    视觉：<code class="font-mono font-medium">{{ modelsMeta.recommended.vision_model }}</code>
                  </span>
                </div>
                <button
                  type="button"
                  class="btn btn-primary min-h-[36px] shrink-0 px-3 text-[12px]"
                  @click="applyRecommendedModels"
                >
                  采用推荐
                </button>
              </div>

              <!-- 搜索与能力筛选 -->
              <div class="space-y-2">
                <div class="flex flex-wrap items-center gap-2">
                  <div class="relative min-w-[180px] flex-1">
                    <SearchIcon
                      class="pointer-events-none absolute top-1/2 left-3 h-4 w-4 -translate-y-1/2 muted"
                      aria-hidden="true"
                    />
                    <input
                      v-model="modelSearch"
                      type="search"
                      class="field field-with-icon min-h-[44px] sm:min-h-[38px] pl-10"
                      placeholder="按模型 ID、名称或描述搜索"
                      aria-label="搜索可用模型"
                    />
                  </div>
                  <label
                    class="inline-flex min-h-[44px] sm:min-h-[38px] cursor-pointer items-center gap-2 rounded-[10px] border border-[var(--field-border)] bg-[var(--field-bg)] px-3 text-[12px] select-none"
                  >
                    <input
                      v-model="includeNonChat"
                      type="checkbox"
                      class="h-4 w-4 accent-[var(--accent)]"
                    />
                    <span>包含非对话模型</span>
                  </label>
                </div>

                <div
                  class="seg-control w-full sm:w-auto"
                  role="group"
                  aria-label="按模型能力筛选"
                >
                  <button
                    v-for="f in MODEL_CAP_FILTERS"
                    :key="f.value"
                    type="button"
                    class="seg-btn"
                    :aria-pressed="modelCapFilter === f.value"
                    @click="modelCapFilter = f.value"
                  >
                    {{ f.label }}
                  </button>
                </div>
              </div>

              <!-- 模型列表 -->
              <p
                v-if="!filteredModels.length"
                class="rounded-xl border border-[var(--line)] px-4 py-6 text-center text-[12px] muted"
              >
                当前筛选条件下没有匹配的模型
              </p>

              <ul
                v-else
                class="max-h-[360px] space-y-2 overflow-y-auto pr-1"
                aria-label="可用模型列表"
              >
                <li
                  v-for="m in filteredModels"
                  :key="m.id"
                  class="rounded-xl border border-[var(--line)] bg-[var(--glass-bg)] px-3 py-2.5"
                >
                  <div class="flex flex-wrap items-start justify-between gap-2">
                    <div class="min-w-0 flex-1">
                      <div class="flex flex-wrap items-center gap-1.5">
                        <span class="text-[13px] font-medium">{{ m.name || m.id }}</span>
                        <code v-if="m.name && m.name !== m.id" class="font-mono text-[11px] muted">
                          {{ m.id }}
                        </code>
                        <span v-if="m.featured" class="badge badge-accent">推荐</span>
                        <span v-if="m.kind && m.kind !== 'chat'" class="badge">{{ m.kind }}</span>
                      </div>
                      <div class="mt-1.5 flex flex-wrap items-center gap-1.5 text-[11px]">
                        <span v-if="m.capabilities.vision === true" class="badge badge-ok">视觉</span>
                        <span v-if="m.capabilities.tools === true" class="badge badge-alt">工具</span>
                        <span v-if="m.capabilities.reasoning === true" class="badge badge-accent">推理</span>
                        <span v-if="m.capabilities.structured_output === true" class="badge">结构化</span>
                        <span v-if="formatTokenCount(m.context_limit)" class="badge tabular-nums">
                          上下文 {{ formatTokenCount(m.context_limit) }}
                        </span>
                        <button
                          type="button"
                          class="inline-flex items-center gap-0.5 text-[11px] muted hover:text-[var(--fg)]"
                          :aria-expanded="Boolean(expandedModelIds[m.id])"
                          @click="toggleModelDetail(m.id)"
                        >
                          <span>{{ expandedModelIds[m.id] ? '收起详情' : '详情' }}</span>
                          <ChevronUp v-if="expandedModelIds[m.id]" class="h-3 w-3" aria-hidden="true" />
                          <ChevronDown v-else class="h-3 w-3" aria-hidden="true" />
                        </button>
                      </div>
                    </div>

                    <div class="flex shrink-0 items-center gap-1.5">
                      <button
                        type="button"
                        class="btn min-h-[36px] px-2.5 text-[12px]"
                        :class="
                          form.llm_text_model.trim() === m.id
                            ? 'border-[var(--accent)] bg-[var(--accent-soft)]'
                            : ''
                        "
                        @click="selectAsTextModel(m.id)"
                      >
                        <Check
                          v-if="form.llm_text_model.trim() === m.id"
                          class="h-3.5 w-3.5 shrink-0"
                          aria-hidden="true"
                        />
                        <span>设为文本</span>
                      </button>
                      <button
                        type="button"
                        class="btn min-h-[36px] px-2.5 text-[12px]"
                        :class="
                          form.llm_vision_model.trim() === m.id
                            ? 'border-[var(--accent)] bg-[var(--accent-soft)]'
                            : ''
                        "
                        @click="selectAsVisionModel(m.id)"
                      >
                        <Check
                          v-if="form.llm_vision_model.trim() === m.id"
                          class="h-3.5 w-3.5 shrink-0"
                          aria-hidden="true"
                        />
                        <span>设为视觉</span>
                      </button>
                    </div>
                  </div>

                  <div
                    v-if="expandedModelIds[m.id]"
                    class="mt-2 space-y-1 border-t border-[var(--line)] pt-2 text-[11.5px] leading-5 muted"
                  >
                    <p v-if="m.description" class="dim">{{ m.description }}</p>
                    <div class="flex flex-wrap items-center gap-x-3 gap-y-1">
                      <span v-if="m.capabilities.input_modalities?.length">
                        输入模态：{{ m.capabilities.input_modalities.join(' / ') }}
                      </span>
                      <span v-if="formatTokenCount(m.output_limit)" class="tabular-nums">
                        输出上限：{{ formatTokenCount(m.output_limit) }}
                      </span>
                      <span v-if="m.zdr === true" class="badge badge-ok">零数据留存</span>
                      <span>
                        来源：{{ m.capabilities.source === 'inferred' ? '能力按名称推断' : '端点元数据' }}
                      </span>
                    </div>
                  </div>
                </li>
              </ul>
            </template>
          </div>

          <div
            v-if="llmTestResult"
            role="status"
            aria-live="polite"
            class="rounded-xl border px-3.5 py-3 text-[12.5px]"
            :style="
              llmTestResult.ok
                ? 'border-color: var(--ok-line); background: var(--ok-bg)'
                : 'border-color: var(--danger-line); background: var(--danger-bg)'
            "
          >
            <template v-if="llmTestResult.ok">
              <div class="flex flex-wrap items-center gap-2 font-medium" style="color: var(--ok)">
                <CheckCircle2 class="h-4 w-4 shrink-0" aria-hidden="true" />
                <span class="tabular-nums">
                  连接成功 · {{ llmTestResult.model }} · {{ llmTestResult.latencyMs }} ms
                </span>
              </div>
              <p v-if="llmTestResult.replyPreview" class="mt-1.5 text-[12px] leading-5 dim">
                返回预览：{{ llmTestResult.replyPreview }}
              </p>
            </template>
            <template v-else>
              <div class="flex items-start gap-2 font-medium" style="color: var(--danger)">
                <XCircle class="mt-0.5 h-4 w-4 shrink-0" aria-hidden="true" />
                <span class="break-all font-mono text-[12px]">{{ llmTestResult.error }}</span>
              </div>
              <p class="mt-1.5 text-[11.5px] leading-5 muted">
                {{ llmErrorHint(llmTestResult.error) }}
              </p>
            </template>
          </div>
        </section>

        <section class="glass space-y-3 px-4 py-4">
          <div class="flex flex-wrap items-center justify-between gap-2">
            <div>
              <h2 class="text-[13px] font-medium">信息分类维度</h2>
              <p class="mt-0.5 text-[11px] muted">
                定义 LLM 归类与阅读端分类信息流的标签集合，保存后即时生效
              </p>
            </div>
            <div class="flex shrink-0 items-center gap-2">
              <button
                type="button"
                class="btn min-h-[38px]"
                :disabled="savingCategories"
                @click="resetDefaultCategories"
              >
                <RotateCcw class="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
                <span>恢复默认 5 类</span>
              </button>
              <button
                type="button"
                class="btn btn-primary min-h-[38px]"
                :disabled="savingCategories || !categories.length"
                @click="saveCategoriesOnly"
              >
                {{ savingCategories ? '保存中…' : '保存分类' }}
              </button>
            </div>
          </div>

          <div class="flex flex-wrap gap-2" role="list" aria-label="当前分类标签">
            <span
              v-for="cat in categories"
              :key="cat"
              role="listitem"
              class="inline-flex min-h-[36px] items-center gap-1.5 rounded-full border border-[var(--line-strong)] bg-[var(--field-bg)] py-1 pr-1.5 pl-3 text-[12.5px]"
            >
              <span>{{ cat }}</span>
              <button
                type="button"
                class="inline-flex h-6 w-6 items-center justify-center rounded-full hover:bg-[var(--glass-bg-hover)] disabled:opacity-35"
                :disabled="categories.length <= 1"
                :aria-label="`删除分类 ${cat}`"
                @click="removeCategory(cat)"
              >
                <X class="h-3.5 w-3.5" aria-hidden="true" />
              </button>
            </span>
          </div>

          <form class="flex flex-col gap-2 sm:flex-row" @submit.prevent="addCategories">
            <input
              v-model="newCategory"
              type="text"
              class="field min-h-[44px] flex-1"
              placeholder="输入新分类名称（单个 ≤16 字，最多 20 项，支持逗号分隔）"
              aria-label="新增分类名称"
              @input="categoryErr = ''"
            />
            <button type="submit" class="btn min-h-[44px] shrink-0">
              <Plus class="h-4 w-4 shrink-0" aria-hidden="true" />
              <span>添加分类</span>
            </button>
          </form>
          <p v-if="categoryErr" role="alert" class="text-[12px]" style="color: var(--danger)">
            {{ categoryErr }}
          </p>
        </section>
      </template>
    </div>

    <!-- 页签 2：推送与过滤 -->
    <div
      id="settings-panel-push"
      role="tabpanel"
      aria-labelledby="settings-tab-push"
      :hidden="activeTab !== 'push'"
      class="space-y-3"
    >
      <div v-if="loading" class="glass px-4 py-8 text-center text-[12px] muted">加载中…</div>
      <template v-else>
        <section class="glass space-y-3 px-4 py-4">
          <h2 class="text-[13px] font-medium">推送</h2>
          <div class="grid gap-3 md:grid-cols-2">
            <label class="block">
              <span class="text-[11px] muted">每分钟上限</span>
              <input v-model.number="form.push_max_per_minute" type="number" min="1" max="60" class="field mt-1" />
            </label>
            <label class="block">
              <span class="text-[11px] muted">重要阈值 0-1</span>
              <input
                v-model.number="form.push_important_threshold"
                type="number"
                step="0.05"
                min="0"
                max="1"
                class="field mt-1"
              />
            </label>
          </div>
          <label class="block">
            <span class="text-[11px] muted">静默时段（每行一个 HH:MM-HH:MM 区间，可写多行，支持跨午夜）</span>
            <textarea v-model="form.quietText" rows="2" class="field mt-1" placeholder="23:00-07:00"></textarea>
          </label>
        </section>

        <section class="glass space-y-3 px-4 py-4">
          <h2 class="text-[13px] font-medium">过滤</h2>
          <div class="space-y-1.5">
            <span class="block text-[11px] muted">初筛模式</span>
            <div
              class="seg-control w-full sm:w-auto sm:min-w-[280px]"
              role="group"
              aria-label="选择消息初筛模式"
            >
              <button
                v-for="opt in filterModeOptions"
                :key="opt.value"
                type="button"
                class="seg-btn"
                :aria-pressed="form.filter_mode === opt.value"
                @click="form.filter_mode = opt.value"
              >
                {{ opt.label }}
              </button>
            </div>
            <p class="text-[11.5px] leading-5 muted">
              {{
                form.filter_mode === 'smart'
                  ? '已启用群达到最短长度的消息自动聚合送 LLM 语义判定；同时始终放行 @所有人、文件卡片与图片；排除规则仍优先拦截。'
                  : '仅命中关键词、自定义包含规则、@我/@所有人、文件卡片或图片的消息才送 LLM 判定，最大程度节省调用量。'
              }}
            </p>
          </div>
          <label class="block">
            <span class="text-[11px] muted">
              最短长度（少于此字数的普通文本跳过判定；@所有人、文件卡片与图片仍放行）
            </span>
            <input v-model.number="form.filter_min_length" type="number" min="0" class="field mt-1" />
          </label>
          <label class="block">
            <span class="text-[11px] muted">
              {{
                form.filter_mode === 'smart'
                  ? '重点关键词（逗号或换行分隔；命中后不受最短长度限制，直接放行送判定）'
                  : '关键词（逗号或换行分隔；严格模式下仅命中关键词、自定义包含规则、@提及或附件的消息才送判定）'
              }}
            </span>
            <textarea v-model="form.keywordsText" rows="3" class="field mt-1" placeholder="实验室, 作业, 报名"></textarea>
          </label>
        </section>
      </template>
    </div>

    <!-- 页签 4：设备与外观 -->
    <div
      id="settings-panel-devices"
      role="tabpanel"
      aria-labelledby="settings-tab-devices"
      :hidden="activeTab !== 'devices'"
      class="space-y-3"
    >
      <section class="glass px-4 py-4">
        <h2 class="text-[13px] font-medium">外观</h2>
        <div class="mt-3 grid grid-cols-3 gap-2">
          <button
            v-for="o in appearances"
            :key="o.value"
            type="button"
            class="btn justify-center gap-2"
            :class="{ 'btn-primary': theme === o.value }"
            :aria-pressed="theme === o.value"
            @click="setTheme(o.value)"
          >
            <component :is="o.icon" class="h-4 w-4 shrink-0" aria-hidden="true" />
            <span>{{ o.label }}</span>
          </button>
        </div>
      </section>

      <section class="glass space-y-4 px-4 py-4">
        <div class="flex items-center justify-between gap-2">
          <div class="flex min-w-0 items-center gap-2">
            <Smartphone class="h-4 w-4 shrink-0 opacity-80" aria-hidden="true" />
            <h2 class="truncate text-[13px] font-medium">设备与配对</h2>
          </div>
          <button
            class="btn min-h-[44px] shrink-0"
            type="button"
            :disabled="devicesLoading"
            @click="loadDevices"
          >
            <RefreshCw
              class="h-3.5 w-3.5 shrink-0"
              :class="{ 'animate-spin': devicesLoading }"
              aria-hidden="true"
            />
            <span>刷新</span>
          </button>
        </div>

        <div class="space-y-2">
          <p class="text-[11px] muted">
            生成一次性 6 位配对码供新设备免主令牌登录，有效期 5 分钟，使用后立即失效。
          </p>
          <div class="flex flex-col gap-2 sm:flex-row">
            <input
              v-model="pairName"
              class="field min-h-[44px] flex-1"
              type="text"
              maxlength="48"
              placeholder="建议设备名（可选，如：我的手机）"
            />
            <button
              class="btn btn-primary min-h-[44px] shrink-0"
              type="button"
              :disabled="pairBusy"
              @click="generatePairCode"
            >
              {{ pairBusy ? '生成中…' : '生成 6 位配对码' }}
            </button>
          </div>
          <label
            class="switch-row"
            :class="{ 'switch-row-disabled': !sessionCanCollect }"
          >
            <span class="min-w-0">
              <span class="block text-[12.5px] font-medium">
                允许作为 Windows 桌面采集端
              </span>
              <span class="block text-[11.5px] muted">
                含消息采集与 OneBot 权限；手机 / PWA 网页端请保持关闭
              </span>
            </span>
            <input
              v-model="pairCanCollect"
              type="checkbox"
              role="switch"
              :disabled="!sessionCanCollect"
              :aria-checked="pairCanCollect ? 'true' : 'false'"
              class="fh-switch mt-0.5"
            />
          </label>
          <p v-if="!sessionCanCollect" class="text-[11.5px] muted">
            当前会话仅限面板访问，只能生成仅面板配对码。
          </p>
        </div>

        <div
          v-if="pairInfo"
          class="rounded-xl border border-[var(--line)] bg-[var(--field-bg)] p-3.5"
          aria-live="polite"
        >
          <div class="flex flex-col gap-3 sm:flex-row sm:items-center sm:justify-between">
            <div class="min-w-0">
              <div class="flex flex-wrap items-center gap-2">
                <span class="text-[11px] muted">一次性配对码</span>
                <span :class="pairInfo.can_collect ? 'badge badge-alt' : 'badge'">
                  {{ pairInfo.can_collect ? '含桌面采集权限' : '仅面板访问' }}
                </span>
              </div>
              <div
                class="mt-1 font-mono text-2xl font-semibold tracking-[0.28em] tabular-nums sm:text-3xl"
                :class="{ 'opacity-45 line-through': pairRemainingSec === 0 }"
              >
                {{ pairInfo.code }}
              </div>
              <div class="mt-1 text-[12px]">
                <span v-if="pairRemainingSec > 0" class="muted">
                  剩余 <span class="font-mono tabular-nums dim">{{ pairCountdownText }}</span>
                </span>
                <span v-else style="color: var(--danger)">配对码已过期，请重新生成</span>
              </div>
            </div>
            <button
              class="btn min-h-[44px] shrink-0"
              type="button"
              :disabled="pairRemainingSec === 0"
              @click="copyPairCode"
            >
              <Check v-if="pairCopied" class="h-4 w-4 shrink-0" aria-hidden="true" />
              <Copy v-else class="h-4 w-4 shrink-0" aria-hidden="true" />
              <span>{{ pairCopied ? '已复制' : '复制配对码' }}</span>
            </button>
          </div>
        </div>

        <p v-if="deviceErr" role="alert" class="text-[12px]" style="color: var(--danger)">
          {{ deviceErr }}
        </p>
        <p v-if="deviceMsg" aria-live="polite" class="text-[12px]" style="color: var(--ok)">
          {{ deviceMsg }}
        </p>

        <div class="space-y-2">
          <div class="text-[12px] font-medium dim">已配对设备</div>
          <div v-if="devicesLoading && !devices.length" class="py-4 text-center text-[12px] muted">
            加载设备中…
          </div>
          <div v-else-if="!devices.length" class="rounded-xl border border-[var(--line)] px-3 py-4 text-center text-[12px] muted">
            暂无已配对设备，可点击上方按钮生成配对码在新设备登录
          </div>
          <ul v-else class="space-y-2">
            <li
              v-for="d in devices"
              :key="d.id"
              class="flex flex-col gap-2 rounded-xl border border-[var(--line)] bg-[var(--field-bg)] p-3 sm:flex-row sm:items-center sm:justify-between"
            >
              <div class="min-w-0 space-y-1">
                <div class="flex flex-wrap items-center gap-2">
                  <span class="truncate text-[13px] font-medium">{{ d.name }}</span>
                  <span v-if="d.active" class="badge badge-ok">有效</span>
                  <span v-else class="badge badge-danger">已吊销</span>
                  <span :class="d.can_collect ? 'badge badge-alt' : 'badge'">
                    {{ d.can_collect ? '桌面采集 + 面板' : '仅面板' }}
                  </span>
                </div>
                <div class="flex flex-wrap gap-x-3 gap-y-0.5 text-[11px] muted">
                  <span>创建：{{ fmtTime(d.created_at) }}</span>
                  <span>最近活跃：{{ d.last_seen_at ? fmtTime(d.last_seen_at) : '尚未活跃' }}</span>
                  <span v-if="d.revoked_at">吊销：{{ fmtTime(d.revoked_at) }}</span>
                </div>
              </div>
              <div v-if="d.active" class="flex shrink-0 flex-wrap items-center gap-2">
                <button
                  v-if="d.can_collect"
                  class="btn min-h-[44px] shrink-0"
                  type="button"
                  :disabled="updatingDeviceId === d.id || revokingId === d.id"
                  @click="toggleDeviceCollect(d, false)"
                >
                  <span>{{ updatingDeviceId === d.id ? '处理中…' : '关闭采集' }}</span>
                </button>
                <button
                  v-else-if="sessionCanCollect"
                  class="btn min-h-[44px] shrink-0"
                  type="button"
                  :disabled="updatingDeviceId === d.id || revokingId === d.id"
                  @click="toggleDeviceCollect(d, true)"
                >
                  <span>{{ updatingDeviceId === d.id ? '处理中…' : '允许采集' }}</span>
                </button>
                <button
                  class="btn btn-danger min-h-[44px] shrink-0"
                  type="button"
                  :disabled="revokingId === d.id || updatingDeviceId === d.id"
                  @click="revokeDevice(d)"
                >
                  <Trash2 class="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
                  <span>{{ revokingId === d.id ? '吊销中…' : '吊销' }}</span>
                </button>
              </div>
            </li>
          </ul>
        </div>
      </section>
    </div>

    <!-- 页签 5：版本与系统 -->
    <div
      id="settings-panel-system"
      role="tabpanel"
      aria-labelledby="settings-tab-system"
      :hidden="activeTab !== 'system'"
      class="space-y-3"
    >
      <section class="glass space-y-4 px-4 py-4">
        <div class="flex flex-wrap items-start justify-between gap-2">
          <div class="min-w-0 space-y-1">
            <div class="flex flex-wrap items-center gap-2">
              <Server class="h-4 w-4 shrink-0 opacity-80" aria-hidden="true" />
              <h2 class="text-[13px] font-medium">服务端版本与更新</h2>
              <span v-if="serverUpdate?.current_version || info?.version" class="badge font-mono">
                v{{ serverUpdate?.current_version || info?.version }}
              </span>
              <span
                v-if="serverUpdate?.available && serverUpdate?.latest_version"
                class="badge badge-ok font-mono"
              >
                有新版本 v{{ serverUpdate.latest_version }}
              </span>
            </div>
            <div class="flex flex-wrap gap-x-3 gap-y-0.5 text-[11.5px] muted">
              <span>状态：{{ applyingServerUpdate ? '下载并重启中…' : serverUpdateStateLabel }}</span>
              <span>
                上次检查：{{
                  serverUpdate?.last_checked_at ? fmtTime(serverUpdate.last_checked_at) : '尚未检查'
                }}
              </span>
            </div>
          </div>
          <button
            type="button"
            class="btn min-h-[44px] shrink-0"
            :disabled="checkingServerUpdate || applyingServerUpdate || serverUpdateLoading"
            @click="onCheckServerUpdate"
          >
            <RefreshCw
              class="h-4 w-4 shrink-0"
              :class="{ 'animate-spin': checkingServerUpdate }"
              aria-hidden="true"
            />
            <span>{{ checkingServerUpdate ? '检查中…' : '立即检查更新' }}</span>
          </button>
        </div>

        <div
          v-if="serverUpdate?.last_result"
          class="rounded-xl border px-3.5 py-2.5 text-[12px]"
          :style="
            serverUpdate.last_result.ok
              ? 'border-color: var(--ok-line); background: var(--ok-bg); color: var(--ok)'
              : 'border-color: var(--warn-line); background: var(--warn-bg); color: var(--warn)'
          "
        >
          <template v-if="serverUpdate.last_result.ok">
            上次升级成功：v{{ serverUpdate.last_result.version }}（{{
              fmtTime(serverUpdate.last_result.finished_at)
            }}）
          </template>
          <template v-else>
            上次升级失败（已自动回滚）：{{ serverUpdate.last_result.error || '未知原因' }}（{{
              fmtTime(serverUpdate.last_result.finished_at)
            }}）
          </template>
        </div>

        <div class="space-y-3 rounded-xl border border-[var(--line)] bg-[var(--field-bg)] p-3.5">
          <fieldset class="space-y-2">
            <legend class="text-[12px] font-medium dim">更新方式</legend>
            <div class="grid gap-2 sm:grid-cols-2">
              <label class="policy-option">
                <input
                  v-model="serverUpdateMode"
                  type="radio"
                  name="server-update-mode"
                  value="manual"
                  class="sr-only"
                  @change="serverUpdateMsg = ''"
                />
                <span class="flex items-center justify-between gap-2 text-[13px] font-medium">
                  <span>手动更新（有新版本提示）</span>
                  <Check
                    v-if="serverUpdateMode === 'manual'"
                    class="h-4 w-4 shrink-0"
                    style="color: var(--accent)"
                    aria-hidden="true"
                  />
                </span>
                <span class="text-[11.5px] leading-4 muted">
                  发现新版本后在管理后台提示，由管理员确认升级
                </span>
              </label>
              <label class="policy-option">
                <input
                  v-model="serverUpdateMode"
                  type="radio"
                  name="server-update-mode"
                  value="auto"
                  class="sr-only"
                  @change="serverUpdateMsg = ''"
                />
                <span class="flex items-center justify-between gap-2 text-[13px] font-medium">
                  <span>自动更新（按周期自动升级）</span>
                  <Check
                    v-if="serverUpdateMode === 'auto'"
                    class="h-4 w-4 shrink-0"
                    style="color: var(--accent)"
                    aria-hidden="true"
                  />
                </span>
                <span class="text-[11.5px] leading-4 muted">
                  按设定周期自动检查并在支持的环境执行升级重启
                </span>
              </label>
            </div>
          </fieldset>

          <div class="flex flex-col gap-2 sm:flex-row sm:items-end">
            <label class="block flex-1">
              <span class="text-[12px] font-medium dim">检查 / 更新周期</span>
              <select
                v-model.number="serverUpdateInterval"
                class="field mt-1 min-h-[44px]"
                @change="serverUpdateMsg = ''"
              >
                <option v-for="opt in serverUpdateIntervalOptions" :key="opt.value" :value="opt.value">
                  {{ opt.label }}
                </option>
              </select>
            </label>
            <button
              type="button"
              class="btn btn-primary min-h-[44px] shrink-0"
              :disabled="savingServerUpdate || applyingServerUpdate"
              @click="onSaveServerUpdatePolicy"
            >
              {{ savingServerUpdate ? '保存中…' : '保存更新策略' }}
            </button>
          </div>
        </div>

        <!-- 发现新版本操作区 -->
        <div
          v-if="serverUpdate?.available"
          role="status"
          aria-live="polite"
          class="space-y-3 rounded-xl border p-3.5"
          style="border-color: var(--ok-line); background: var(--ok-bg)"
        >
          <div class="flex flex-wrap items-center justify-between gap-2">
            <div class="flex items-center gap-2">
              <span class="badge badge-ok">发现新版本</span>
              <span class="font-mono text-sm font-semibold">v{{ serverUpdate.latest_version }}</span>
            </div>
            <span v-if="serverUpdate.pub_date" class="text-[11px] muted">
              {{ serverUpdate.pub_date }}
            </span>
          </div>

          <p
            v-if="serverUpdate.notes"
            class="max-h-40 overflow-auto rounded-lg border border-[var(--line)] bg-[var(--field-bg)] p-2.5 text-[12px] leading-5 whitespace-pre-wrap dim"
          >
            {{ serverUpdate.notes }}
          </p>

          <div v-if="applyingServerUpdate" class="space-y-1.5">
            <div class="text-[12px] dim">下载并重启中，正在等待服务端恢复上线…</div>
            <div class="progress-track" role="progressbar" aria-label="服务端升级进度">
              <div class="progress-fill progress-indeterminate" />
            </div>
          </div>

          <template v-else-if="serverUpdate.can_apply">
            <div
              v-if="confirmApplyOpen"
              class="space-y-2.5 rounded-xl border border-[var(--line-strong)] bg-[var(--field-bg)] p-3"
            >
              <p class="text-[12.5px]">
                确认立即升级服务端至
                <span class="font-mono font-semibold">v{{ serverUpdate.latest_version }}</span>？
                升级期间服务将短暂重启（约 5–15 秒），失败会自动回滚。
              </p>
              <div class="flex flex-wrap gap-2">
                <button
                  type="button"
                  class="btn btn-primary min-h-[44px]"
                  @click="onConfirmApplyServerUpdate"
                >
                  <Download class="h-4 w-4 shrink-0" aria-hidden="true" />
                  <span>确认升级并重启</span>
                </button>
                <button
                  type="button"
                  class="btn min-h-[44px]"
                  @click="confirmApplyOpen = false"
                >
                  取消
                </button>
              </div>
            </div>
            <div v-else class="flex flex-wrap gap-2">
              <button
                type="button"
                class="btn btn-primary min-h-[44px]"
                @click="confirmApplyOpen = true"
              >
                <Download class="h-4 w-4 shrink-0" aria-hidden="true" />
                <span>立即更新服务端</span>
              </button>
              <a
                v-if="serverUpdate.release_url"
                :href="serverUpdate.release_url"
                target="_blank"
                rel="noopener noreferrer"
                class="btn min-h-[44px]"
              >
                <ExternalLink class="h-4 w-4 shrink-0" aria-hidden="true" />
                <span>查看 Release</span>
              </a>
            </div>
          </template>

          <div v-else class="space-y-2">
            <p class="text-[12.5px] dim">
              当前服务器未安装 systemd 更新助手，请查看部署文档或手动下载升级。
            </p>
            <a
              v-if="serverUpdate.release_url"
              :href="serverUpdate.release_url"
              target="_blank"
              rel="noopener noreferrer"
              class="btn min-h-[44px]"
            >
              <ExternalLink class="h-4 w-4 shrink-0" aria-hidden="true" />
              <span>打开 Release 页面</span>
            </a>
          </div>
        </div>

        <p
          v-if="serverUpdateErr"
          role="alert"
          class="text-[12px]"
          style="color: var(--danger)"
        >
          {{ serverUpdateErr }}
        </p>
        <p
          v-if="serverUpdateMsg"
          role="status"
          aria-live="polite"
          class="text-[12px]"
          style="color: var(--ok)"
        >
          {{ serverUpdateMsg }}
        </p>
      </section>

      <section class="glass space-y-1 px-4 py-3 text-[12px] muted">
        <p>版本：{{ info?.version || '—' }}</p>
        <p v-if="info?.onebot?.ws_bind || info?.onebot?.small_http">
          OneBot 通道：{{
            info?.onebot?.small_http
              ? `${info.onebot.small_http} → ${info.onebot.ws_bind || '—'}`
              : info?.onebot?.ws_bind
          }}
        </p>
        <p>识图：{{ info?.vision?.mode }}（最大边 {{ info?.vision?.max_edge_px }}px）</p>
        <p v-if="Object.keys(editable).length">面板覆盖项：{{ Object.keys(editable).join('、') }}</p>
      </section>
    </div>
  </div>
</template>
