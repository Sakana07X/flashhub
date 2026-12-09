import { ref } from 'vue'
import type { UpdateMode } from './api'

export type { UpdateMode }

export interface UpdatePolicyConfig {
  mode: UpdateMode
  interval_hours: number
}

export interface DesktopNotificationConfig {
  enabled: boolean
}

export type CollectorAuthMode = 'custom_token' | 'session' | 'none' | string

export const DESKTOP_NOTIFICATION_CONFIG_EVENT = 'flashhub:desktop-notification-config'

export interface RelayPublicConfig {
  enabled: boolean
  auto_start: boolean
  listen: string
  account: string
  has_collector_token: boolean
  collector_token_masked: string
  upstream: string
}

export interface RelayUserConfig {
  enabled: boolean
  auto_start: boolean
  listen: string
  account: string
  collector_token: string
  upstream: string
}

export interface WechatUserConfig {
  enabled: boolean
  bridge_url: string
}

export type WechatCollectorMode = 'native' | 'wx-bridge'

export interface WechatPublicConfig {
  mode: WechatCollectorMode
  enabled: boolean
  auto_start: boolean
  data_dir: string
  account: string
  backfill_hours: number
  include_groups: boolean
  include_private: boolean
  allowed_chats: string[]
  has_collector_token: boolean
  collector_token_masked: string
  bridge_url: string
}

export interface WechatConfigInput {
  mode: WechatCollectorMode
  enabled?: boolean
  auto_start: boolean
  data_dir: string
  account: string
  backfill_hours: number
  include_groups: boolean
  include_private: boolean
  allowed_chats: string[]
  collector_token?: string
  clear_collector_token?: boolean
  bridge_url: string
}

export interface WechatCapabilitiesStatus {
  key_found: boolean
  schema_ok: boolean
  realtime: boolean
  history: boolean
  media: boolean
}

export interface WechatCollectorStatus {
  enabled: boolean
  auto_start: boolean
  running: boolean
  configured: boolean
  auth_mode?: CollectorAuthMode
  mode: WechatCollectorMode
  bridge_url: string
  reachable: boolean
  wechat_running: boolean
  wechat_version: string | null
  data_dir: string | null
  account: string | null
  key_source: 'none' | 'memory' | 'pe_static' | 'manual' | string
  capabilities: WechatCapabilitiesStatus
  decrypted_dbs: number
  pending: number
  dead: number
  forwarded: number
  failed: number
  last_heartbeat_at: number | null
  last_checked_at: number | null
  last_error: string | null
}

export type OneBotMode = 'receive_only' | 'bidirectional' | 'send_only'
export type OneBotTransport = 'reverse_ws' | 'forward_ws'

export interface OneBotInstancePublicConfig {
  id: string
  name: string
  enabled: boolean
  auto_start: boolean
  mode: OneBotMode
  transport: OneBotTransport
  listen: string
  forward_url: string
  has_access_token: boolean
  access_token_masked: string
  has_collector_token: boolean
  collector_token_masked: string
  upstream: string
  use_for_push: boolean
  bot_enabled: boolean
}

export interface OneBotInstanceInput {
  id: string
  name: string
  enabled: boolean
  auto_start: boolean
  mode: OneBotMode
  transport: OneBotTransport
  listen: string
  forward_url: string
  access_token?: string
  clear_access_token?: boolean
  collector_token?: string
  upstream: string
  use_for_push: boolean
  bot_enabled: boolean
}

export interface OneBotInstanceStatus {
  id: string
  name: string
  running: boolean
  configured: boolean
  auth_mode?: CollectorAuthMode
  mode: OneBotMode
  transport: OneBotTransport
  listen: string
  forward_url: string
  ws_url: string
  use_for_push: boolean
  bot_enabled: boolean
  client_connected: boolean
  upstream_connected: boolean
  self_id: string | null
  pending: number
  dead: number
  forwarded: number
  failed: number
  blocked_sends: number
  last_heartbeat_at: number | null
  last_error: string | null
}

export interface DesktopPublicConfig {
  configured: boolean
  server: string | null
  custom_titlebar?: boolean
  relay: RelayPublicConfig
  onebot_instances?: OneBotInstancePublicConfig[]
  wechat: WechatPublicConfig
  update?: UpdatePolicyConfig
  notifications?: DesktopNotificationConfig
}

export interface ServerTestResult {
  ok: boolean
  normalized_url: string
  version?: string
  llm_enabled?: boolean
  owner_configured?: boolean
  error?: string
}

export interface DesktopUpdateStatus {
  current_version: string
  mode: UpdateMode
  interval_hours: number
  available: boolean
  version: string | null
  notes: string | null
  pub_date: string | null
  release_url: string | null
  last_checked_at: number | null
  state: 'idle' | 'checking' | 'downloading' | 'installing' | 'failed'
  error: string | null
}

export type UpdateCheckResult = DesktopUpdateStatus

export interface UpdaterProgressPayload {
  event?: string
  downloaded?: number
  total?: number
  percent?: number
  chunk_length?: number
  content_length?: number
  message?: string
}

export interface DesktopCollectorsStatus {
  has_session_token?: boolean
  qq_relay: {
    running: boolean
    configured: boolean
    listen: string
    account: string
    ws_url: string
    pending: number
    dead: number
    forwarded: number
    failed: number
    last_heartbeat_at: number | null
    last_error: string | null
  }
  onebot_instances?: OneBotInstanceStatus[]
  wechat: WechatCollectorStatus
}

type TauriInvoke = <T = unknown>(cmd: string, args?: Record<string, unknown>) => Promise<T>
type TauriUnlisten = () => void
type TauriListen = <T = unknown>(
  event: string,
  handler: (event: { payload: T }) => void,
) => Promise<TauriUnlisten>

interface TauriWindow extends Window {
  __TAURI__?: {
    core?: { invoke?: TauriInvoke }
    event?: { listen?: TauriListen }
  }
  __TAURI_INTERNALS__?: {
    invoke?: TauriInvoke
  }
}

function getInvoke(): TauriInvoke | null {
  if (typeof window === 'undefined') return null
  const win = window as TauriWindow
  return win.__TAURI__?.core?.invoke ?? win.__TAURI_INTERNALS__?.invoke ?? null
}

function getListen(): TauriListen | null {
  if (typeof window === 'undefined') return null
  const win = window as TauriWindow
  return win.__TAURI__?.event?.listen ?? null
}

export function isTauriEnv(): boolean {
  return getInvoke() !== null
}

export function hasTauriEventApi(): boolean {
  return getListen() !== null
}

export function formatDesktopError(err: unknown, fallback: string): string {
  if (typeof err === 'string') {
    const trimmed = err.trim()
    if (trimmed) return trimmed
  } else if (err instanceof Error) {
    const trimmed = err.message.trim()
    if (trimmed) return trimmed
  } else if (err && typeof err === 'object' && 'message' in err) {
    const msg = (err as { message?: unknown }).message
    if (typeof msg === 'string') {
      const trimmed = msg.trim()
      if (trimmed) return trimmed
    }
  }
  return fallback
}

function requireInvoke(): TauriInvoke {
  const invoke = getInvoke()
  if (!invoke) {
    throw new Error('当前不在桌面客户端环境中')
  }
  return invoke
}

export async function getDesktopConfig(): Promise<DesktopPublicConfig | null> {
  const invoke = getInvoke()
  if (!invoke) return null
  return invoke<DesktopPublicConfig>('get_desktop_config')
}

export async function testServerUrl(url: string): Promise<ServerTestResult> {
  const invoke = getInvoke()
  if (!invoke) {
    return {
      ok: false,
      normalized_url: url.trim(),
      error: '当前不在桌面客户端环境中',
    }
  }
  return invoke<ServerTestResult>('test_server_url', { url })
}

export async function saveServerUrl(url: string): Promise<string> {
  const invoke = requireInvoke()
  return invoke<string>('save_server_url', { url })
}

export async function openServerSetup(): Promise<void> {
  const invoke = getInvoke()
  if (!invoke) return
  await invoke<void>('open_server_setup')
}

export async function getAppVersion(): Promise<string | null> {
  const invoke = getInvoke()
  if (!invoke) return null
  return invoke<string>('get_app_version')
}

export async function getUpdateStatus(): Promise<DesktopUpdateStatus | null> {
  const invoke = getInvoke()
  if (!invoke) return null
  return invoke<DesktopUpdateStatus>('get_update_status')
}

export async function saveUpdateConfig(config: UpdatePolicyConfig): Promise<DesktopUpdateStatus> {
  const invoke = requireInvoke()
  return invoke<DesktopUpdateStatus>('save_update_config', { config })
}

export async function checkUpdate(): Promise<DesktopUpdateStatus | null> {
  const invoke = getInvoke()
  if (!invoke) return null
  return invoke<DesktopUpdateStatus>('check_update')
}

export async function listenDesktopUpdateAvailable(
  handler: (status: DesktopUpdateStatus) => void,
): Promise<(() => void) | null> {
  const listen = getListen()
  if (!listen) return null
  try {
    return await listen<DesktopUpdateStatus>('desktop-update-available', (ev) => {
      if (ev && ev.payload) handler(ev.payload)
    })
  } catch {
    return null
  }
}

export async function installUpdate(
  onProgress?: (payload: UpdaterProgressPayload) => void,
): Promise<void> {
  const invoke = requireInvoke()
  const listen = getListen()
  let unlisten: TauriUnlisten | null = null
  if (listen && onProgress) {
    try {
      unlisten = await listen<UpdaterProgressPayload>('updater-progress', (ev) => {
        if (ev && ev.payload) onProgress(ev.payload)
      })
    } catch {
      unlisten = null
    }
  }
  try {
    await invoke<void>('install_update')
  } finally {
    if (unlisten) {
      try {
        unlisten()
      } catch {
        /* ignore */
      }
    }
  }
}

export async function openExternalUrl(url: string): Promise<void> {
  const invoke = getInvoke()
  if (invoke) {
    await invoke<void>('open_external_url', { url })
    return
  }
  if (typeof window !== 'undefined') {
    window.open(url, '_blank', 'noopener,noreferrer')
  }
}

export async function getCollectorsStatus(): Promise<DesktopCollectorsStatus | null> {
  const invoke = getInvoke()
  if (!invoke) return null
  return invoke<DesktopCollectorsStatus>('get_collectors_status')
}

export async function saveCollectorConfig(payload: {
  relay: RelayUserConfig
  wechat: WechatUserConfig
}): Promise<DesktopPublicConfig> {
  const invoke = requireInvoke()
  return invoke<DesktopPublicConfig>('save_collector_config', payload)
}

export async function startQqRelay(): Promise<DesktopCollectorsStatus> {
  const invoke = requireInvoke()
  return invoke<DesktopCollectorsStatus>('start_qq_relay')
}

export async function stopQqRelay(): Promise<DesktopCollectorsStatus> {
  const invoke = requireInvoke()
  return invoke<DesktopCollectorsStatus>('stop_qq_relay')
}

export async function probeWxBridge(): Promise<DesktopCollectorsStatus> {
  const invoke = requireInvoke()
  return invoke<DesktopCollectorsStatus>('probe_wx_bridge')
}

export async function getCollectorLogs(): Promise<string[]> {
  const invoke = getInvoke()
  if (!invoke) return []
  return invoke<string[]>('get_collector_logs')
}

export async function saveOneBotInstance(
  instance: OneBotInstanceInput,
): Promise<DesktopPublicConfig> {
  const invoke = requireInvoke()
  return invoke<DesktopPublicConfig>('save_onebot_instance', { instance })
}

export async function deleteOneBotInstance(id: string): Promise<DesktopPublicConfig> {
  const invoke = requireInvoke()
  return invoke<DesktopPublicConfig>('delete_onebot_instance', { id })
}

export async function startOneBotInstance(id: string): Promise<DesktopCollectorsStatus> {
  const invoke = requireInvoke()
  return invoke<DesktopCollectorsStatus>('start_onebot_instance', { id })
}

export async function stopOneBotInstance(id: string): Promise<DesktopCollectorsStatus> {
  const invoke = requireInvoke()
  return invoke<DesktopCollectorsStatus>('stop_onebot_instance', { id })
}

export async function getOneBotLogs(id: string): Promise<string[]> {
  const invoke = getInvoke()
  if (!invoke) return []
  return invoke<string[]>('get_onebot_logs', { id })
}

export async function saveWechatConfig(config: WechatConfigInput): Promise<DesktopPublicConfig> {
  const invoke = requireInvoke()
  return invoke<DesktopPublicConfig>('save_wechat_config', { config })
}

export async function startWechatCollector(): Promise<DesktopCollectorsStatus> {
  const invoke = requireInvoke()
  return invoke<DesktopCollectorsStatus>('start_wechat_collector')
}

export async function stopWechatCollector(): Promise<DesktopCollectorsStatus> {
  const invoke = requireInvoke()
  return invoke<DesktopCollectorsStatus>('stop_wechat_collector')
}

export async function rescanWechatKeys(
  manualKey?: string | null,
): Promise<DesktopCollectorsStatus> {
  const invoke = requireInvoke()
  return invoke<DesktopCollectorsStatus>('rescan_wechat_keys', {
    payload: { manual_key: manualKey ?? null },
  })
}

export async function getWechatLogs(): Promise<string[]> {
  const invoke = getInvoke()
  if (!invoke) return []
  return invoke<string[]>('get_wechat_logs')
}

export async function syncSessionToken(
  token: string | null,
): Promise<DesktopCollectorsStatus | null> {
  const invoke = getInvoke()
  if (!invoke) return null
  try {
    const normalized = token && token.trim() ? token.trim() : null
    return await invoke<DesktopCollectorsStatus>('sync_session_token', {
      token: normalized,
    })
  } catch {
    return null
  }
}

export async function captureWechatMediaKey(): Promise<DesktopCollectorsStatus | null> {
  const invoke = getInvoke()
  if (!invoke) return null
  return invoke<DesktopCollectorsStatus>('capture_wechat_media_key')
}

export async function saveNotificationConfig(
  enabled: boolean,
): Promise<DesktopPublicConfig | null> {
  const invoke = getInvoke()
  if (!invoke) return null
  const cfg = await invoke<DesktopPublicConfig>('save_notification_config', {
    config: { enabled },
  })
  if (typeof window !== 'undefined') {
    window.dispatchEvent(
      new CustomEvent<boolean>(DESKTOP_NOTIFICATION_CONFIG_EVENT, {
        detail: cfg.notifications?.enabled ?? enabled,
      }),
    )
  }
  return cfg
}

export async function sendDesktopNotification(title: string, body: string): Promise<boolean> {
  const invoke = getInvoke()
  if (!invoke) return false
  try {
    return Boolean(await invoke<boolean>('send_desktop_notification', { title, body }))
  } catch {
    return false
  }
}

const CUSTOM_TITLEBAR_CACHE_KEY = 'flashhub.custom_titlebar'

function readCachedCustomTitlebar(): boolean {
  if (!isTauriEnv()) return false
  try {
    return sessionStorage.getItem(CUSTOM_TITLEBAR_CACHE_KEY) === '1'
  } catch {
    return false
  }
}

function writeCachedCustomTitlebar(enabled: boolean) {
  try {
    sessionStorage.setItem(CUSTOM_TITLEBAR_CACHE_KEY, enabled ? '1' : '0')
  } catch {
    /* 隐私模式或存储受限时忽略 */
  }
}

export const customTitlebarEnabled = ref(readCachedCustomTitlebar())
let customTitlebarChecked = false

function applyTitlebarHeightVar(enabled: boolean) {
  if (typeof document === 'undefined') return
  document.documentElement.style.setProperty('--titlebar-h', enabled ? '34px' : '0px')
}

if (customTitlebarEnabled.value) {
  applyTitlebarHeightVar(true)
}

export async function detectCustomTitlebar(force = false): Promise<boolean> {
  if (!isTauriEnv()) {
    customTitlebarEnabled.value = false
    applyTitlebarHeightVar(false)
    return false
  }
  if (customTitlebarChecked && !force) {
    return customTitlebarEnabled.value
  }
  customTitlebarChecked = true
  try {
    const cfg = await getDesktopConfig()
    const enabled = cfg?.custom_titlebar === true
    customTitlebarEnabled.value = enabled
    applyTitlebarHeightVar(enabled)
    writeCachedCustomTitlebar(enabled)
    return enabled
  } catch {
    customTitlebarEnabled.value = false
    applyTitlebarHeightVar(false)
    writeCachedCustomTitlebar(false)
    return false
  }
}

export async function windowStartDragging(): Promise<void> {
  const invoke = getInvoke()
  if (!invoke) return
  try {
    await invoke<void>('window_start_dragging')
  } catch {
    /* 兼容非桌面或旧版桌面壳 */
  }
}

export async function windowMinimize(): Promise<void> {
  const invoke = getInvoke()
  if (!invoke) return
  try {
    await invoke<void>('window_minimize')
  } catch {
    /* 兼容非桌面或旧版桌面壳 */
  }
}

export async function windowToggleMaximize(): Promise<boolean> {
  const invoke = getInvoke()
  if (!invoke) return false
  try {
    return Boolean(await invoke<boolean>('window_toggle_maximize'))
  } catch {
    return false
  }
}

export async function windowIsMaximized(): Promise<boolean> {
  const invoke = getInvoke()
  if (!invoke) return false
  try {
    return Boolean(await invoke<boolean>('window_is_maximized'))
  } catch {
    return false
  }
}

export async function windowClose(): Promise<void> {
  const invoke = getInvoke()
  if (!invoke) return
  try {
    await invoke<void>('window_close')
  } catch {
    /* 兼容非桌面或旧版桌面壳 */
  }
}

export async function setDesktopWindowTheme(theme: 'light' | 'dark' | 'system'): Promise<void> {
  const invoke = getInvoke()
  if (!invoke) return
  try {
    await invoke<void>('set_window_theme', { theme })
  } catch {
    /* 兼容非桌面或旧版桌面壳 */
  }
}
