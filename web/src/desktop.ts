import type { UpdateMode } from './api'

export type { UpdateMode }

export interface UpdatePolicyConfig {
  mode: UpdateMode
  interval_hours: number
}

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
  relay: RelayPublicConfig
  onebot_instances?: OneBotInstancePublicConfig[]
  wechat: WechatUserConfig
  update?: UpdatePolicyConfig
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
  wechat: {
    enabled: boolean
    bridge_url: string
    reachable: boolean
    mode: 'wx-bridge' | 'native-planned'
    last_checked_at: number | null
    last_error: string | null
  }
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
