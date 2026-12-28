import type { Overview, TokenRecord } from './types'

const API_BASE = '/api/admin/v1'

let overviewCsrf = ''

export class ApiError extends Error {
  status: number

  constructor(status: number, message: string) {
    super(message)
    this.status = status
  }
}

export function setOverviewCsrf(value: string): void {
  overviewCsrf = value
}

export function readCsrfCookie(): string {
  const match = document.cookie.match(/(?:^|; )cfbrouter_csrf=([^;]*)/)
  if (!match) return ''
  try {
    return decodeURIComponent(match[1])
  } catch {
    return match[1]
  }
}

export function getCsrfToken(): string {
  return readCsrfCookie() || overviewCsrf
}

function redirectToLogin(): never {
  window.location.assign('/auth/login')
  throw new ApiError(401, 'Sign in required')
}

async function parseError(res: Response): Promise<string> {
  try {
    const data = (await res.json()) as { error?: unknown; message?: unknown }
    if (typeof data.error === 'string' && data.error) return data.error
    if (typeof data.message === 'string' && data.message) return data.message
  } catch {
    /* ignore non-json error bodies */
  }
  return `HTTP ${res.status}`
}

async function request<T>(path: string, init: RequestInit = {}, absolute = false): Promise<T> {
  const headers = new Headers(init.headers)
  if (init.body && !headers.has('Content-Type')) {
    headers.set('Content-Type', 'application/json')
  }
  const method = (init.method ?? 'GET').toUpperCase()
  if (method !== 'GET' && method !== 'HEAD') {
    const token = getCsrfToken()
    if (token) headers.set('X-CSRF-Token', token)
  }

  const res = await fetch(absolute ? path : `${API_BASE}${path}`, {
    ...init,
    headers,
    credentials: 'same-origin',
  })

  if (res.status === 401) redirectToLogin()
  if (!res.ok) throw new ApiError(res.status, await parseError(res))
  if (res.status === 204) return undefined as T

  const text = await res.text()
  if (!text) return undefined as T
  return JSON.parse(text) as T
}

function asNumber(value: unknown): number {
  return typeof value === 'number' && Number.isFinite(value) ? value : 0
}

function asString(value: unknown): string {
  return typeof value === 'string' ? value : ''
}

function asStringArray(value: unknown): string[] {
  return Array.isArray(value) ? value.filter((item): item is string => typeof item === 'string') : []
}

export function normalizeOverview(raw: unknown): Overview {
  const data = raw && typeof raw === 'object' ? (raw as Record<string, unknown>) : {}
  const statsRaw = data.stats && typeof data.stats === 'object' ? (data.stats as Record<string, unknown>) : {}
  const agents = Array.isArray(data.agents) ? data.agents : []
  const jobs = Array.isArray(data.jobs) ? data.jobs : []

  return {
    csrf: asString(data.csrf),
    stats: {
      queued: asNumber(statsRaw.queued),
      running: asNumber(statsRaw.running),
      succeeded: asNumber(statsRaw.succeeded),
      failed: asNumber(statsRaw.failed),
      expired: asNumber(statsRaw.expired),
      cancelled: asNumber(statsRaw.cancelled),
      direct: asNumber(statsRaw.direct),
      direct_failed: asNumber(statsRaw.direct_failed),
    },
    agents: agents.map((item) => {
      const agent = item && typeof item === 'object' ? (item as Record<string, unknown>) : {}
      const profiles = Array.isArray(agent.profiles) ? agent.profiles : []
      return {
        id: asString(agent.id),
        name: asString(agent.name),
        idle: Boolean(agent.idle) && !asNumber(agent.busy),
        reason: asString(agent.reason),
        warm: asStringArray(agent.warm),
        profiles: profiles.map((profile) => {
          const row = profile && typeof profile === 'object' ? (profile as Record<string, unknown>) : {}
          return {
            id: asString(row.id),
            model: asString(row.model),
            operation: asString(row.operation),
          }
        }),
      }
    }),
    jobs: jobs.map((item) => {
      const job = item && typeof item === 'object' ? (item as Record<string, unknown>) : {}
      return {
        id: asString(job.id),
        app_id: asString(job.app_id),
        status: asString(job.status),
        model: asString(job.model),
        operation: asString(job.operation),
        accepted_at: asString(job.accepted_at),
        attempts: asNumber(job.attempts),
      }
    }),
  }
}

export function normalizeTokens(raw: unknown): TokenRecord[] {
  const list = Array.isArray(raw) ? raw : []
  return list.map((item) => {
    const token = item && typeof item === 'object' ? (item as Record<string, unknown>) : {}
    return {
      id: asString(token.id),
      app_id: asString(token.app_id),
      scopes: asStringArray(token.scopes),
      models: asStringArray(token.models),
      inboxes: asStringArray(token.inboxes),
    }
  })
}

export async function fetchOverview(): Promise<Overview> {
  const overview = normalizeOverview(await request<unknown>('/overview'))
  if (overview.csrf) setOverviewCsrf(overview.csrf)
  return overview
}

export async function fetchTokens(): Promise<TokenRecord[]> {
  return normalizeTokens(await request<unknown>('/tokens'))
}

export async function cancelJob(id: string, appId: string): Promise<void> {
  await request(`/jobs/${encodeURIComponent(id)}/cancel`, {
    method: 'POST',
    body: JSON.stringify({ app_id: appId }),
  })
}

export async function createInvitation(): Promise<string> {
  const data = await request<{ invitation?: unknown }>('/invitations', {
    method: 'POST',
    body: JSON.stringify({}),
  })
  if (typeof data?.invitation !== 'string' || !data.invitation) {
    throw new ApiError(500, 'The server did not return an invitation')
  }
  return data.invitation
}

export async function deleteAgent(id: string): Promise<void> {
  await request(`/agents/${encodeURIComponent(id)}`, { method: 'DELETE' })
}

export async function createToken(payload: {
  app_id: string
  scopes: string[]
  models: string[]
  inboxes: string[]
}): Promise<string> {
  const data = await request<{ token?: unknown }>('/tokens', {
    method: 'POST',
    body: JSON.stringify(payload),
  })
  if (typeof data?.token !== 'string' || !data.token) {
    throw new ApiError(500, 'The server did not return a token')
  }
  return data.token
}

export async function deleteToken(id: string): Promise<void> {
  await request(`/tokens/${encodeURIComponent(id)}`, { method: 'DELETE' })
}

export async function logout(): Promise<void> {
  await request('/auth/logout', { method: 'POST' }, true)
}
