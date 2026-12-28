import type { Stats } from '../types'

const ROWS: Array<{ key: keyof Stats; label: string; tone: string }> = [
  { key: 'queued', label: 'Queued', tone: 'queued' },
  { key: 'running', label: 'Running', tone: 'running' },
  { key: 'succeeded', label: 'Succeeded', tone: 'succeeded' },
  { key: 'failed', label: 'Failed', tone: 'failed' },
  { key: 'expired', label: 'Expired', tone: 'expired' },
  { key: 'cancelled', label: 'Cancelled', tone: 'cancelled' },
  { key: 'direct', label: 'Direct requests', tone: 'direct' },
  { key: 'direct_failed', label: 'Failed direct requests', tone: 'failed' },
]

export function StatusGraph({ stats }: { stats: Stats }) {
  const max = Math.max(1, ...ROWS.map((row) => stats[row.key]))
  const total = ROWS.slice(0, 6).reduce((sum, row) => sum + stats[row.key], 0)

  return (
    <div className="graph" role="img" aria-label="Requests by status">
      {ROWS.map((row) => {
        const value = stats[row.key]
        const width = `${(value / max) * 100}%`
        return (
          <div className="graph-row" key={row.key}>
            <span className="graph-label">{row.label}</span>
            <div className="graph-track">
              <div className={`graph-fill tone-${row.tone}`} style={{ width }} />
            </div>
            <span className="graph-value">{value.toLocaleString('en-US')}</span>
          </div>
        )
      })}
      <p className="muted graph-note">
        Total jobs · {total.toLocaleString('en-US')}. Counts come from the latest server overview.
      </p>
    </div>
  )
}
