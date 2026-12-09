import { syncSessionToken } from './desktop'
import { markOnline, saveImportantCache, savePushesCache } from './offline'

const TOKEN_KEY = 'flashhub.token'
export const UNAUTHORIZED_EVENT = 'flashhub:unauthorized'
export const SERVER_VERSION_EVENT = 'flashhub:server-version'

let sessionCollectorAllowed: boolean | null = null
let lastSyncedDesktopToken: string | null | undefined = undefined
let lastSyncedDesktopPromise: Promise<void> = Promise.resolve()

function syncDesktopTokenDedup(nextToken: string | null): Promise<void> {
  const normalized = nextToken && nextToken.trim() ? nextToken.trim() : null
  if (lastSyncedDesktopToken === normalized) {
    return lastSyncedDesktopPromise
  }
  lastSyncedDesktopToken = normalized
  const p = syncSessionToken(normalized).then(() => undefined)
  lastSyncedDesktopPromise = p
  return p
}

export function getToken(): string {
  return localStorage.getItem(TOKEN_KEY) || ''
}

export function getSessionCollectorAllowed(): boolean | null {
  return sessionCollectorAllowed
}

export function setToken(
  t: string,
  opts?: { syncCollector?: boolean | 'defer' },
): Promise<void> {
  if (!t) {
    localStorage.removeItem(TOKEN_KEY)
    sessionCollectorAllowed = null
    return syncDesktopTokenDedup(null)
  }
  localStorage.setItem(TOKEN_KEY, t)
  if (opts?.syncCollector === 'defer') {
    return Promise.resolve()
  }
  if (opts?.syncCollector === false) {
    sessionCollectorAllowed = false
    return syncDesktopTokenDedup(null)
  }
  if (opts?.syncCollector === true) {
    sessionCollectorAllowed = true
    return syncDesktopTokenDedup(t)
  }
  return syncDesktopTokenDedup(t)
}

export function syncDesktopSessionFromStatus(auth?: StatusAuthInfo): Promise<void> {
  if (typeof auth?.can_collect !== 'boolean') {
    return Promise.resolve()
  }
  sessionCollectorAllowed = auth.can_collect
  const currentToken = getToken()
  return syncDesktopTokenDedup(auth.can_collect && currentToken ? currentToken : null)
}

export async function syncDesktopSessionWithServer(): Promise<boolean | null> {
  if (!getToken()) {
    sessionCollectorAllowed = null
    await syncDesktopTokenDedup(null)
    return null
  }
  try {
    await api.status()
    return sessionCollectorAllowed
  } catch {
    return sessionCollectorAllowed
  }
}

export class ApiError extends Error {
  code: string
  constructor(code: string, message: string) {
    super(message)
    this.name = 'ApiError'
    this.code = code
  }
}

async function parseJsonOrThrow<T = any>(res: Response): Promise<T> {
  let data: any
  try {
    data = await res.json()
  } catch {
    throw new ApiError('BAD_RESPONSE', `服务返回异常（HTTP ${res.status}）`)
  }
  if (!res.ok || data?.ok === false) {
    const e = data?.error
    const code = typeof e === 'string' ? 'ERROR' : e?.code || `HTTP_${res.status}`
    const msg = typeof e === 'string' ? e : e?.message || `请求失败（HTTP ${res.status}）`
    throw new ApiError(code, msg)
  }
  return data as T
}

async function req<T = any>(path: string, init: RequestInit = {}): Promise<T> {
  const token = getToken()
  const res = await fetch(path, {
    ...init,
    headers: {
      'Content-Type': 'application/json',
      ...(token ? { Authorization: `Bearer ${token}` } : {}),
      ...(init.headers || {}),
    },
  })
  if (res.status === 401) {
    void setToken('')
    if (typeof window !== 'undefined' && window.location.pathname !== '/login') {
      window.dispatchEvent(new CustomEvent(UNAUTHORIZED_EVENT))
    }
    throw new ApiError('UNAUTHORIZED', '访问令牌无效')
  }
  return parseJsonOrThrow<T>(res)
}

async function reqPublic<T = any>(path: string, init: RequestInit = {}): Promise<T> {
  const res = await fetch(path, {
    ...init,
    headers: {
      'Content-Type': 'application/json',
      ...(init.headers || {}),
    },
  })
  return parseJsonOrThrow<T>(res)
}

export interface CollectorRow {
  id: number
  name: string
  platform: string
  version: string | null
  status: string
  online: boolean
  last_seen: number
  meta: Record<string, any> | null
}

export interface OneBotOnlineInstance {
  id: string
  mode: 'receive_only' | 'bidirectional' | 'send_only'
  connected: boolean
  self_id: string | null
  can_send: boolean
  use_for_push: boolean
  bot_enabled: boolean
  connected_at: number
}

export interface StatusAuthInfo {
  kind: 'master' | 'device'
  device_id?: string | null
  can_collect: boolean
}

export interface StatusResp {
  ok: boolean
  version: string
  messages: number
  important: number
  pending_push: number
  pending_sources: number
  auth?: StatusAuthInfo
  filter?: { passed: number; rejected: number }
  aggregate?: { pending_windows: number; batches: number }
  llm?: {
    enabled: boolean
    judged: number
    important: number
    failed: number
    last_error?: string | null
    last_error_at?: number | null
  }
  rules?: number
  onebot?: {
    small?: string
    big?: string
    instances?: OneBotOnlineInstance[]
  }
  collectors?: CollectorRow[]
}

export interface Dialog {
  role: string
  content: string
}

export interface PersonaRow {
  persona_id: string
  name: string
  system_prompt: string
  begin_dialogs: Dialog[]
  tools: string[] | null
  skills: string[] | null
  custom_error_message: string | null
  folder_id: string | null
  sort_order: number
  created_at: number
  updated_at: number
}

export interface PersonaInput {
  persona_id?: string
  name?: string
  system_prompt: string
  begin_dialogs?: Dialog[]
  tools?: string[] | null
  skills?: string[] | null
  custom_error_message?: string | null
  sort_order?: number
}

export interface FolderRow {
  folder_id: string
  name: string
  parent_id: string | null
  description: string | null
  sort_order: number
}

export interface BindingRow {
  id: number
  persona_id: string
  scope: string
  target: string
  priority: number
}

export interface BotPolicyConfig {
  enabled: boolean
  builtin_commands: boolean
  llm_qa: boolean
  allow_private: boolean
  allow_group: boolean
  send_only_allow_group: boolean
  group_require_at_or_prefix: boolean
  owner_only: boolean
  command_prefix: string
}

export type ApiKeySource = 'panel' | 'file' | 'none'
export type FilterMode = 'smart' | 'strict'

export interface BackfillImportantResp {
  ok: boolean
  hours: number
  scanned: number
  filtered_out: number
  batches: number
  judged_batches: number
  failed_batches: number
  important_created: number
  truncated: boolean
  last_error?: string | null
}

export interface SettingsResp {
  ok?: boolean
  owner_qq?: string
  owner_qq_source?: 'panel' | 'file' | 'none'
  api_key_set?: boolean
  api_key_source?: ApiKeySource
  api_key_file_set?: boolean
  llm?: {
    enabled?: boolean
    base_url?: string
    text_model?: string
    vision_model?: string
  }
  push?: {
    max_per_minute?: number
    quiet_hours?: string[]
    important_threshold?: number
  }
  filter?: {
    mode?: FilterMode
    min_length?: number
    keywords?: string[]
  }
  categories?: string[]
  bot?: Partial<BotPolicyConfig>
  bot_policy?: Partial<BotPolicyConfig>
  editable?: Record<string, string>
  [key: string]: any
}

export interface SettingsPatch {
  owner_qq?: string
  llm_base_url?: string
  llm_text_model?: string
  llm_vision_model?: string
  llm_api_key?: string
  llm_categories?: string[]
  push_max_per_minute?: number
  push_quiet_hours?: string[]
  push_important_threshold?: number
  filter_mode?: FilterMode
  filter_min_length?: number
  filter_keywords?: string[]
  bot_enabled?: boolean
  bot_builtin_commands?: boolean
  bot_llm_qa?: boolean
  bot_allow_private?: boolean
  bot_allow_group?: boolean
  bot_send_only_allow_group?: boolean
  bot_group_require_at_or_prefix?: boolean
  bot_owner_only?: boolean
  bot_command_prefix?: string
}

export interface RuleRow {
  id: number
  kind: string
  pattern: string
  action: string
  priority: number
  enabled: number
}

export interface RuleInput {
  kind: string
  pattern: string
  action: string
  priority: number
}

export interface MessageRow {
  id: number
  platform: string
  group_id: string
  group_name: string | null
  sender_id: string
  sender_name: string | null
  message_id: string
  text: string
  ts: number
}

export interface SourceRow {
  id: number
  platform: string
  scope: 'group' | 'private'
  external_id: string
  name: string | null
  status: 'pending' | 'enabled' | 'ignored'
  last_seen_at: number
  message_count: number
  preview: string | null
}

export interface ImportantRow {
  id: number
  message_id: number
  score: number
  category: string
  summary: string
  action: string | null
  deadline: string | null
  notified: boolean
  handled?: boolean
  handled_at?: number | null
  created_at: number
  text: string
  group_id: string
  group_name: string | null
  sender_name: string | null
  ts: number
}

export interface ImportantCounts {
  total: number
  unhandled: number
  with_deadline: number
  by_category: Record<string, number>
}

export interface ImportantQuery {
  category?: string
  source?: string
  q?: string
  handled?: '0' | '1' | 'all'
  has_deadline?: boolean
  before?: number
  limit?: number
}

export interface ImportantListResp {
  ok?: boolean
  items: ImportantRow[]
  next_before: number | null
  categories?: string[]
  counts?: ImportantCounts
}

export interface PushRow {
  id: number
  kind: string
  payload: any
  status: string
  retry: number
  created_at: number
  sent_at: number | null
}

export interface PairCodeResp {
  ok: boolean
  code: string
  expires_at: number
  ttl_sec: number
  can_collect?: boolean
}

export interface ClaimPairResp {
  ok: boolean
  id: string
  name: string
  token: string
  created_at: number
  can_collect?: boolean
}

export interface DeviceRow {
  id: string
  name: string
  created_at: number
  last_seen_at: number | null
  revoked_at: number | null
  active: boolean
  can_collect?: boolean
}

export type UpdateMode = 'manual' | 'auto'

export interface LlmTestResp {
  ok: true
  model: string
  latency_ms: number
  reply_preview?: string
}

export interface LlmModelCapabilities {
  vision: boolean | null
  tools: boolean | null
  reasoning: boolean | null
  structured_output: boolean | null
  audio: boolean | null
  video: boolean | null
  pdf: boolean | null
  temperature: boolean | null
  input_modalities: string[]
  source: 'metadata' | 'inferred'
}

export interface LlmModelInfo {
  id: string
  name: string
  owned_by?: string | null
  kind: string
  description?: string | null
  context_limit?: number | null
  output_limit?: number | null
  featured: boolean
  zdr?: boolean | null
  capabilities: LlmModelCapabilities
}

export interface LlmModelsResp {
  ok: true
  source_url: string
  provider: string
  opencode_compat: boolean
  total: number
  recommended: {
    text_model?: string | null
    vision_model?: string | null
  }
  models: LlmModelInfo[]
}

export interface ServerUpdateApplyResult {
  ok: boolean
  version: string
  finished_at: number
  error?: string | null
}

export interface ServerUpdateStatus {
  ok?: boolean
  current_version: string
  latest_version: string | null
  available: boolean
  mode: UpdateMode
  interval_hours: number
  last_checked_at: number | null
  notes: string | null
  pub_date: string | null
  release_url: string | null
  state: 'idle' | 'checking' | 'downloading' | 'applying' | 'failed'
  can_apply: boolean
  last_error: string | null
  last_result: ServerUpdateApplyResult | null
}

export const api = {
  status: () =>
    req<StatusResp>('/api/status').then((res) => {
      if (typeof res.auth?.can_collect === 'boolean') {
        void syncDesktopSessionFromStatus(res.auth)
      }
      return res
    }),
  collectors: () => req<{ ok: boolean; items: CollectorRow[] }>('/api/collectors'),
  createPairCode: (name?: string, canCollect?: boolean) => {
    const body: { name?: string; can_collect?: boolean } = {}
    if (name?.trim()) body.name = name.trim()
    if (canCollect !== undefined) body.can_collect = Boolean(canCollect)
    return req<PairCodeResp>('/api/pair/code', {
      method: 'POST',
      body: JSON.stringify(body),
    })
  },
  claimPairCode: (code: string, name?: string) =>
    reqPublic<ClaimPairResp>('/api/pair/claim', {
      method: 'POST',
      body: JSON.stringify(name?.trim() ? { code, name: name.trim() } : { code }),
    }),
  devices: () => req<{ items: DeviceRow[] }>('/api/devices'),
  updateDevice: (id: string, body: { can_collect: boolean }) =>
    req<{ ok: boolean; id: string; can_collect: boolean }>(
      `/api/devices/${encodeURIComponent(id)}`,
      {
        method: 'PATCH',
        body: JSON.stringify({ can_collect: Boolean(body.can_collect) }),
      },
    ),
  revokeDevice: (id: string) =>
    req<{ revoked: boolean }>(`/api/devices/${encodeURIComponent(id)}`, { method: 'DELETE' }),
  sources: (status = '') => req<{ items: SourceRow[] }>(`/api/sources${status ? `?status=${status}` : ''}`),
  setSource: (id: number, status: string) =>
    req(`/api/sources/${id}`, { method: 'PATCH', body: JSON.stringify({ status }) }),
  messages: (params: { source?: string; q?: string; before?: number; limit?: number } = {}) => {
    const qs = new URLSearchParams()
    for (const [k, v] of Object.entries(params)) if (v !== undefined && v !== '') qs.set(k, String(v))
    return req<{ items: MessageRow[]; next_before: number | null }>(`/api/messages?${qs}`)
  },
  important: (params: number | ImportantQuery = 50, opts?: { skipCache?: boolean }) => {
    const query: ImportantQuery = typeof params === 'number' ? { limit: params } : params
    const qs = new URLSearchParams()
    if (query.category) qs.set('category', query.category)
    if (query.source) qs.set('source', query.source)
    if (query.q) qs.set('q', query.q)
    if (query.handled) qs.set('handled', query.handled)
    if (query.has_deadline) qs.set('has_deadline', 'true')
    if (query.before !== undefined) qs.set('before', String(query.before))
    if (query.limit !== undefined) qs.set('limit', String(query.limit))
    const suffix = qs.toString()
    return req<ImportantListResp>(`/api/important${suffix ? `?${suffix}` : ''}`).then((res) => {
      markOnline()
      if (!opts?.skipCache && Array.isArray(res.items) && res.items.length > 0) {
        void saveImportantCache(res.items)
      }
      return res
    })
  },
  setImportantHandled: (id: number, handled: boolean) =>
    req<{ ok: boolean; id: number; handled: boolean; handled_at: number | null }>(
      `/api/important/${id}`,
      {
        method: 'PATCH',
        body: JSON.stringify({ handled }),
      },
    ),
  backfillImportant: (body?: { hours?: number; limit?: number }) =>
    req<BackfillImportantResp>('/api/important/backfill', {
      method: 'POST',
      body: JSON.stringify(body ?? {}),
    }),
  pushes: (limit = 50) =>
    req<{ items: PushRow[] }>(`/api/pushes?limit=${limit}`).then((res) => {
      markOnline()
      void savePushesCache(res.items)
      return res
    }),
  settings: () => req<SettingsResp>('/api/settings'),
  testLlm: (body?: { base_url?: string; model?: string; api_key?: string }) =>
    req<LlmTestResp>('/api/llm/test', {
      method: 'POST',
      body: JSON.stringify(body ?? {}),
    }),
  listLlmModels: (body?: { base_url?: string; api_key?: string }) =>
    req<LlmModelsResp>('/api/llm/models', {
      method: 'POST',
      body: JSON.stringify(body ?? {}),
    }),
  pushTest: (text = '') =>
    req<{ ok: boolean; id: number }>('/api/push/test', {
      method: 'POST',
      body: JSON.stringify(text ? { text } : {}),
    }),
  outbound: () =>
    req<{
      items: Array<{
        id: number
        kind: string
        target: string
        text: string
        status: string
        error: string | null
        created_at: number
      }>
    }>('/api/outbound'),
  testPush: (text?: string) =>
    req<{ id: number }>('/api/push/test', {
      method: 'POST',
      body: JSON.stringify(text ? { text } : {}),
    }),
  saveSettings: (body: SettingsPatch) =>
    req<{
      saved: string[]
      warning?: string | null
      editable: Record<string, string>
      owner_qq_source?: 'panel' | 'file' | 'none'
      api_key_set?: boolean
      api_key_source?: ApiKeySource
      api_key_file_set?: boolean
    }>('/api/settings', {
      method: 'PUT',
      body: JSON.stringify(body),
    }),
  rules: () => req<{ items: RuleRow[] }>('/api/rules'),
  addRule: (body: RuleInput) =>
    req<{ id: number }>('/api/rules', { method: 'POST', body: JSON.stringify(body) }),
  setRule: (id: number, enabled: boolean) =>
    req(`/api/rules/${id}`, { method: 'PATCH', body: JSON.stringify({ enabled }) }),
  removeRule: (id: number) =>
    req<{ deleted: boolean }>(`/api/rules/${id}`, { method: 'DELETE' }),
  personas: () => req<{ items: PersonaRow[] }>('/api/personas'),
  createPersona: (body: PersonaInput) =>
    req<PersonaRow>('/api/personas', { method: 'POST', body: JSON.stringify(body) }),
  updatePersona: (id: string, body: PersonaInput) =>
    req<PersonaRow>(`/api/personas/${id}`, { method: 'PATCH', body: JSON.stringify(body) }),
  removePersona: (id: string) =>
    req<{ deleted: boolean }>(`/api/personas/${id}`, { method: 'DELETE' }),
  folders: () => req<{ items: FolderRow[] }>('/api/persona-folders'),
  bindings: () => req<{ items: BindingRow[] }>('/api/persona-bindings'),
  addBinding: (body: { persona_id: string; scope: string; target: string; priority: number }) =>
    req('/api/persona-bindings', { method: 'POST', body: JSON.stringify(body) }),
  removeBinding: (id: number) =>
    req<{ deleted: boolean }>(`/api/persona-bindings/${id}`, { method: 'DELETE' }),
  health: (signal?: AbortSignal) =>
    reqPublic<{
      ok?: boolean
      version?: string
      llm_enabled?: boolean
      owner_configured?: boolean
      uptime_s?: number
    }>('/api/health', signal ? { signal } : {}),
  serverUpdateStatus: () => req<ServerUpdateStatus>('/api/update/status'),
  saveServerUpdateConfig: (patch: { mode?: UpdateMode; interval_hours?: number }) =>
    req<ServerUpdateStatus>('/api/update/config', {
      method: 'PUT',
      body: JSON.stringify(patch),
    }),
  checkServerUpdate: () =>
    req<ServerUpdateStatus>('/api/update/check', {
      method: 'POST',
    }),
  applyServerUpdate: () =>
    req<ServerUpdateStatus>('/api/update/apply', {
      method: 'POST',
    }),
}

export function fmtTime(ms: number): string {
  const d = new Date(ms)
  const now = Date.now()
  const sameDay = new Date(now).toDateString() === d.toDateString()
  const hm = `${String(d.getHours()).padStart(2, '0')}:${String(d.getMinutes()).padStart(2, '0')}`
  if (sameDay) return hm
  return `${d.getMonth() + 1}/${d.getDate()} ${hm}`
}
