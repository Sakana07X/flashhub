const TOKEN_KEY = 'imhub.token'

export function getToken(): string {
  return localStorage.getItem(TOKEN_KEY) || ''
}

export function setToken(t: string) {
  if (t) localStorage.setItem(TOKEN_KEY, t)
  else localStorage.removeItem(TOKEN_KEY)
}

export class ApiError extends Error {
  code: string
  constructor(code: string, message: string) {
    super(message)
    this.code = code
  }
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
    setToken('')
    throw new ApiError('UNAUTHORIZED', '访问令牌无效')
  }
  let data: any
  try {
    data = await res.json()
  } catch {
    throw new ApiError('BAD_RESPONSE', `服务返回异常（HTTP ${res.status}）`)
  }
  if (!data.ok) throw new ApiError(data.error?.code || 'ERROR', data.error?.message || '请求失败')
  return data as T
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
  created_at: number
  text: string
  group_id: string
  group_name: string | null
  sender_name: string | null
  ts: number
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

export const api = {
  status: () => req('/api/status'),
  sources: (status = '') => req<{ items: SourceRow[] }>(`/api/sources${status ? `?status=${status}` : ''}`),
  setSource: (id: number, status: string) =>
    req(`/api/sources/${id}`, { method: 'PATCH', body: JSON.stringify({ status }) }),
  messages: (params: { source?: string; q?: string; before?: number; limit?: number } = {}) => {
    const qs = new URLSearchParams()
    for (const [k, v] of Object.entries(params)) if (v !== undefined && v !== '') qs.set(k, String(v))
    return req<{ items: MessageRow[]; next_before: number | null }>(`/api/messages?${qs}`)
  },
  important: (limit = 50) => req<{ items: ImportantRow[] }>(`/api/important?limit=${limit}`),
  pushes: (limit = 50) => req<{ items: PushRow[] }>(`/api/pushes?limit=${limit}`),
  settings: () => req('/api/settings'),
}

export function fmtTime(ms: number): string {
  const d = new Date(ms)
  const now = Date.now()
  const sameDay = new Date(now).toDateString() === d.toDateString()
  const hm = `${String(d.getHours()).padStart(2, '0')}:${String(d.getMinutes()).padStart(2, '0')}`
  if (sameDay) return hm
  return `${d.getMonth() + 1}/${d.getDate()} ${hm}`
}
