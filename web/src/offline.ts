import { reactive } from 'vue'
import type { ImportantRow, PushRow } from './api'

export interface OfflineSnapshot {
  synced_at: number
  important: ImportantRow[]
  pushes: PushRow[]
}

const DB_NAME = 'flashhub-offline'
const DB_VERSION = 1
const STORE_NAME = 'cache'
const SNAPSHOT_KEY = 'snapshot'
const OFFLINE_SESSION_KEY = 'flashhub.offline'
const MAX_ITEMS = 200
const RECONNECT_TIMEOUT_MS = 3000
const WARM_SYNC_COOLDOWN_MS = 5 * 60 * 1000

type TauriInvoke = <T = unknown>(cmd: string, args?: Record<string, unknown>) => Promise<T>

function getTauriInvoke(): TauriInvoke | null {
  if (typeof window === 'undefined') return null
  const win = window as unknown as {
    __TAURI__?: { core?: { invoke?: TauriInvoke } }
    __TAURI_INTERNALS__?: { invoke?: TauriInvoke }
  }
  return win.__TAURI__?.core?.invoke ?? win.__TAURI_INTERNALS__?.invoke ?? null
}

export function isTauriEnv(): boolean {
  return getTauriInvoke() !== null
}

export function isLocalOfflineOrigin(): boolean {
  if (typeof window === 'undefined') return false
  return window.location.hostname === 'tauri.localhost' || window.location.protocol === 'tauri:'
}

export function hasOfflineSession(): boolean {
  if (typeof sessionStorage === 'undefined') return false
  try {
    return sessionStorage.getItem(OFFLINE_SESSION_KEY) === '1'
  } catch {
    return false
  }
}

function setOfflineSession(active: boolean): void {
  if (typeof sessionStorage === 'undefined') return
  try {
    if (active) sessionStorage.setItem(OFFLINE_SESSION_KEY, '1')
    else sessionStorage.removeItem(OFFLINE_SESSION_KEY)
  } catch {
    /* ignore */
  }
}

function stripOfflineQuery(): void {
  if (typeof location === 'undefined' || !hasOfflineQuery()) return
  const params = new URLSearchParams(location.search)
  params.delete('offline')
  const qs = params.toString()
  window.history.replaceState(
    window.history.state,
    '',
    location.pathname + (qs ? '?' + qs : '') + location.hash,
  )
}

export function hasOfflineQuery(search?: string): boolean {
  const raw = search ?? (typeof location !== 'undefined' ? location.search : '')
  try {
    return new URLSearchParams(raw).get('offline') === '1'
  } catch {
    return false
  }
}

export function isNetworkError(err: unknown): boolean {
  if (typeof err === 'object' && err !== null && typeof (err as { code?: unknown }).code === 'string') {
    return false
  }
  if (typeof navigator !== 'undefined' && !navigator.onLine) {
    return true
  }
  if (err instanceof TypeError) {
    return true
  }
  if (err instanceof DOMException && (err.name === 'AbortError' || err.name === 'TimeoutError')) {
    return true
  }
  return false
}

export const offlineState = reactive<{
  active: boolean
  syncedAt: number | null
  reconnecting: boolean
  serverUrl: string
  reconnectFailed: boolean
}>({
  active: false,
  syncedAt: null,
  reconnecting: false,
  serverUrl: '',
  reconnectFailed: false,
})

function normalizeSnapshot(raw: unknown): OfflineSnapshot | null {
  if (!raw || typeof raw !== 'object') return null
  const obj = raw as Partial<OfflineSnapshot>
  const syncedAt = typeof obj.synced_at === 'number' && Number.isFinite(obj.synced_at) ? obj.synced_at : 0
  const important = Array.isArray(obj.important) ? obj.important.slice(0, MAX_ITEMS) : []
  const pushes = Array.isArray(obj.pushes) ? obj.pushes.slice(0, MAX_ITEMS) : []
  if (syncedAt <= 0 && important.length === 0 && pushes.length === 0) return null
  return { synced_at: syncedAt, important, pushes }
}

function openDb(): Promise<IDBDatabase | null> {
  if (typeof indexedDB === 'undefined') return Promise.resolve(null)
  return new Promise((resolve) => {
    try {
      const req = indexedDB.open(DB_NAME, DB_VERSION)
      req.onupgradeneeded = () => {
        const db = req.result
        if (!db.objectStoreNames.contains(STORE_NAME)) {
          db.createObjectStore(STORE_NAME)
        }
      }
      req.onsuccess = () => resolve(req.result)
      req.onerror = () => resolve(null)
      req.onblocked = () => resolve(null)
    } catch {
      resolve(null)
    }
  })
}

async function readIdbSnapshot(): Promise<OfflineSnapshot | null> {
  const db = await openDb()
  if (!db) return null
  return new Promise((resolve) => {
    try {
      const tx = db.transaction(STORE_NAME, 'readonly')
      const req = tx.objectStore(STORE_NAME).get(SNAPSHOT_KEY)
      req.onsuccess = () => {
        resolve(normalizeSnapshot(req.result))
      }
      req.onerror = () => resolve(null)
      tx.oncomplete = () => db.close()
      tx.onerror = () => db.close()
      tx.onabort = () => db.close()
    } catch {
      try {
        db.close()
      } catch {
        /* ignore */
      }
      resolve(null)
    }
  })
}

async function writeIdbSnapshot(snapshot: OfflineSnapshot): Promise<boolean> {
  const db = await openDb()
  if (!db) return false
  return new Promise((resolve) => {
    try {
      const tx = db.transaction(STORE_NAME, 'readwrite')
      tx.objectStore(STORE_NAME).put(snapshot, SNAPSHOT_KEY)
      tx.oncomplete = () => {
        db.close()
        resolve(true)
      }
      tx.onerror = () => {
        db.close()
        resolve(false)
      }
      tx.onabort = () => {
        db.close()
        resolve(false)
      }
    } catch {
      try {
        db.close()
      } catch {
        /* ignore */
      }
      resolve(false)
    }
  })
}

async function clearIdbSnapshot(): Promise<void> {
  const db = await openDb()
  if (!db) return
  return new Promise((resolve) => {
    try {
      const tx = db.transaction(STORE_NAME, 'readwrite')
      tx.objectStore(STORE_NAME).delete(SNAPSHOT_KEY)
      tx.oncomplete = () => {
        db.close()
        resolve()
      }
      tx.onerror = () => {
        db.close()
        resolve()
      }
      tx.onabort = () => {
        db.close()
        resolve()
      }
    } catch {
      try {
        db.close()
      } catch {
        /* ignore */
      }
      resolve()
    }
  })
}

async function readTauriSnapshot(): Promise<OfflineSnapshot | null> {
  const invoke = getTauriInvoke()
  if (!invoke) return null
  try {
    const raw = await invoke<OfflineSnapshot | null>('load_offline_cache')
    return normalizeSnapshot(raw)
  } catch {
    return null
  }
}

async function fetchServerUrl(): Promise<void> {
  const invoke = getTauriInvoke()
  if (!invoke || !isLocalOfflineOrigin() || offlineState.serverUrl) return
  try {
    const url = await invoke<string>('get_server_url')
    if (typeof url === 'string' && url.trim()) {
      offlineState.serverUrl = url.trim()
    }
  } catch {
    /* ignore */
  }
}

function mergeByIdDesc<T extends { id: number; created_at: number }>(
  existing: T[],
  incoming: T[],
): T[] {
  const byId = new Map<number, T>()
  for (const item of existing) {
    byId.set(item.id, item)
  }
  for (const item of incoming) {
    byId.set(item.id, item)
  }
  return Array.from(byId.values())
    .sort((a, b) => b.created_at - a.created_at || b.id - a.id)
    .slice(0, MAX_ITEMS)
}

let writeQueue: Promise<void> = Promise.resolve()

function enqueueSnapshotUpdate(
  patch: Partial<Pick<OfflineSnapshot, 'important' | 'pushes'>>,
): Promise<void> {
  writeQueue = writeQueue
    .catch(() => {})
    .then(async () => {
      try {
        const current = await readIdbSnapshot()
        const next: OfflineSnapshot = {
          synced_at: Date.now(),
          important: patch.important
            ? mergeByIdDesc(current?.important ?? [], patch.important)
            : (current?.important ?? []).slice(0, MAX_ITEMS),
          pushes: patch.pushes
            ? mergeByIdDesc(current?.pushes ?? [], patch.pushes)
            : (current?.pushes ?? []).slice(0, MAX_ITEMS),
        }
        const saved = await writeIdbSnapshot(next)
        offlineState.syncedAt = next.synced_at

        const invoke = getTauriInvoke()
        if (saved && invoke) {
          void invoke('save_offline_cache', { snapshot: next }).catch((e) => {
            console.warn('[offline] save_offline_cache failed:', e)
          })
        }
      } catch {
        /* 隐私模式或存储受限时静默降级 */
      }
    })
  return writeQueue
}

export function clearOfflineCache(): Promise<void> {
  offlineState.active = false
  offlineState.reconnectFailed = false
  offlineState.reconnecting = false
  offlineState.serverUrl = ''
  offlineState.syncedAt = null
  setOfflineSession(false)
  lastWarmSyncAt = 0
  writeQueue = writeQueue
    .catch(() => {})
    .then(async () => {
      try {
        await clearIdbSnapshot()
        const invoke = getTauriInvoke()
        if (invoke) {
          void invoke('save_offline_cache', {
            snapshot: { synced_at: 0, important: [], pushes: [] },
          }).catch(() => {
            /* ignore */
          })
        }
      } catch {
        /* ignore */
      }
    })
  return writeQueue
}

export function saveImportantCache(items: ImportantRow[]): Promise<void> {
  return enqueueSnapshotUpdate({ important: items })
}

export function savePushesCache(items: PushRow[]): Promise<void> {
  return enqueueSnapshotUpdate({ pushes: items })
}

export async function loadOfflineSnapshot(): Promise<OfflineSnapshot | null> {
  try {
    const [idbSnap, tauriSnap] = await Promise.all([readIdbSnapshot(), readTauriSnapshot()])
    let chosen: OfflineSnapshot | null = null
    if (idbSnap && tauriSnap) {
      chosen = tauriSnap.synced_at > idbSnap.synced_at ? tauriSnap : idbSnap
    } else {
      chosen = idbSnap ?? tauriSnap
    }
    if (chosen && chosen.synced_at > 0) {
      offlineState.syncedAt = chosen.synced_at
    }
    return chosen
  } catch {
    return null
  }
}

export function markOffline(): void {
  offlineState.active = true
  if (isLocalOfflineOrigin() || (isTauriEnv() && hasOfflineQuery())) {
    setOfflineSession(true)
  }
  if (offlineState.syncedAt === null) {
    void loadOfflineSnapshot()
  }
  void fetchServerUrl()
}

export function markOnline(): void {
  offlineState.active = false
  offlineState.reconnectFailed = false
  setOfflineSession(false)
}

export async function probeHealth(timeoutMs = RECONNECT_TIMEOUT_MS): Promise<boolean> {
  const controller = new AbortController()
  const timer = window.setTimeout(() => controller.abort(), timeoutMs)
  try {
    let res = await fetch('/api/health', {
      method: 'HEAD',
      cache: 'no-store',
      signal: controller.signal,
    })
    if (res.status === 405) {
      res = await fetch('/api/health', {
        method: 'GET',
        cache: 'no-store',
        signal: controller.signal,
      })
    }
    return res.ok
  } catch {
    return false
  } finally {
    window.clearTimeout(timer)
  }
}

export async function retryReconnect(): Promise<boolean> {
  if (offlineState.reconnecting) return false
  offlineState.reconnecting = true
  offlineState.reconnectFailed = false

  try {
    const invoke = getTauriInvoke()
    if (invoke && isLocalOfflineOrigin()) {
      const ok = await invoke<boolean>('reconnect_server')
      if (ok) {
        markOnline()
        return true
      }
      offlineState.reconnectFailed = true
      return false
    }

    const ok = await probeHealth(RECONNECT_TIMEOUT_MS)
    if (!ok) {
      offlineState.reconnectFailed = true
      return false
    }

    stripOfflineQuery()
    markOnline()
    return true
  } catch {
    offlineState.reconnectFailed = true
    return false
  } finally {
    offlineState.reconnecting = false
  }
}

let lastWarmSyncAt = 0
let warmSyncInFlight = false

/** 在线态后台预热离线缓存（5 分钟内去重，不阻塞视图渲染） */
export function runWarmOfflineSync(task: () => Promise<unknown>): void {
  if (offlineState.active || warmSyncInFlight) return
  const now = Date.now()
  if (now - lastWarmSyncAt < WARM_SYNC_COOLDOWN_MS) return
  warmSyncInFlight = true
  lastWarmSyncAt = now
  void task()
    .catch(() => {
      /* 后台预热失败不影响主界面 */
    })
    .finally(() => {
      warmSyncInFlight = false
    })
}

function initOfflineState(): void {
  if (typeof window === 'undefined') return
  const localOffline = isLocalOfflineOrigin()
  const hasToken = Boolean(localStorage.getItem('flashhub.token'))
  const initialOffline =
    (localOffline && (isTauriEnv() || hasOfflineQuery() || hasOfflineSession())) ||
    (hasToken && (hasOfflineQuery() || (typeof navigator !== 'undefined' && !navigator.onLine)))
  if (initialOffline) {
    markOffline()
  }

  window.addEventListener('offline', () => {
    if (isLocalOfflineOrigin() || localStorage.getItem('flashhub.token')) {
      markOffline()
    }
  })

  window.addEventListener('online', () => {
    if (!offlineState.active) return
    if (isLocalOfflineOrigin()) {
      if (isTauriEnv()) {
        void retryReconnect()
      }
      return
    }
    void probeHealth(RECONNECT_TIMEOUT_MS).then((ok) => {
      if (ok) {
        stripOfflineQuery()
        markOnline()
      }
    })
  })
}

initOfflineState()
