export type JobStatus =
  | 'queued'
  | 'running'
  | 'succeeded'
  | 'failed'
  | 'expired'
  | 'cancelled'
  | string

export type AgentProfile = {
  id: string
  model: string
  operation: string
}

export type Agent = {
  id: string
  name: string
  idle: boolean
  reason: string
  profiles: AgentProfile[]
  warm: string[]
}

export type Job = {
  id: string
  app_id: string
  status: JobStatus
  model: string
  operation: string
  accepted_at: string
  attempts: number
}

export type Stats = {
  queued: number
  running: number
  succeeded: number
  failed: number
  expired: number
  cancelled: number
  direct: number
  direct_failed: number
}

export type Overview = {
  agents: Agent[]
  jobs: Job[]
  stats: Stats
  csrf: string
}

export type TokenRecord = {
  id: string
  app_id: string
  scopes: string[]
  models: string[]
  inboxes: string[]
}

export type TabId = 'overview' | 'agents' | 'jobs' | 'tokens' | 'invitations'

export const TOKEN_SCOPES = [
  { id: 'jobs:submit', label: 'Submit jobs' },
  { id: 'jobs:read', label: 'Read jobs' },
  { id: 'jobs:cancel', label: 'Cancel jobs' },
  { id: 'models:read', label: 'List models' },
  { id: 'inbox:receive', label: 'Receive inbox messages' },
  { id: 'inbox:ack', label: 'Acknowledge inbox messages' },
  { id: 'inference:direct', label: 'Direct inference' },
] as const

export const STATUS_LABELS: Record<string, string> = {
  accepted: 'Accepted',
  leased: 'Assigned',
  queued: 'Queued',
  running: 'Running',
  succeeded: 'Succeeded',
  failed: 'Failed',
  expired: 'Expired',
  cancelled: 'Cancelled',
}

export const EMPTY_STATS: Stats = {
  queued: 0,
  running: 0,
  succeeded: 0,
  failed: 0,
  expired: 0,
  cancelled: 0,
  direct: 0,
  direct_failed: 0,
}
