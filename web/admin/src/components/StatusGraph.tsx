import { Meter } from '@cofob2/design-system-react'
import type { Stats } from '../types'

const ROWS: Array<[keyof Stats, string]> = [
  ['queued', 'Queued'],
  ['running', 'Running'],
  ['succeeded', 'Succeeded'],
  ['failed', 'Failed'],
  ['expired', 'Expired'],
  ['cancelled', 'Cancelled'],
]

export function StatusGraph({ stats }: { stats: Stats }) {
  const total = ROWS.reduce((sum, [key]) => sum + stats[key], 0)
  return (
    <div className="graph">
      {ROWS.map(([key, label]) => (
        <Meter
          key={key}
          label={label}
          max={Math.max(total, 1)}
          value={stats[key]}
          valueLabel={stats[key].toLocaleString('en-US')}
          showValue
        />
      ))}
      <p className="muted">{total.toLocaleString('en-US')} queued and processed jobs</p>
    </div>
  )
}
