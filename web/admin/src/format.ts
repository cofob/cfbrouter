import { STATUS_LABELS } from './types'

export function formatTime(value: string): string {
  const date = new Date(value)
  if (Number.isNaN(date.getTime())) return value || '—'
  return date.toLocaleString('en-US')
}

export function formatClock(ms: number): string {
  return new Date(ms).toLocaleTimeString('en-US')
}

export function statusLabel(status: string): string {
  return STATUS_LABELS[status] ?? status
}

export function formatPercent(value: number): string {
  return `${(Math.round(value * 1000) / 10).toLocaleString('en-US')}%`
}

export function splitList(value: string): string[] {
  return value
    .split(/[\s,;]+/)
    .map((item) => item.trim())
    .filter(Boolean)
}

export function countBy<T>(items: T[], pick: (item: T) => string): Array<[string, number]> {
  const map = new Map<string, number>()
  for (const item of items) {
    const key = pick(item) || '—'
    map.set(key, (map.get(key) ?? 0) + 1)
  }
  return [...map.entries()].sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0], 'en'))
}
