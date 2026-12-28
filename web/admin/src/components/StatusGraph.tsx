import type { Stats } from '../types'

const ROWS: Array<{ key: keyof Stats; label: string; tone: string }> = [
  { key: 'queued', label: 'В очереди', tone: 'queued' },
  { key: 'running', label: 'Выполняется', tone: 'running' },
  { key: 'succeeded', label: 'Успешно', tone: 'succeeded' },
  { key: 'failed', label: 'Ошибка', tone: 'failed' },
  { key: 'expired', label: 'Истекло', tone: 'expired' },
  { key: 'cancelled', label: 'Отменено', tone: 'cancelled' },
  { key: 'direct', label: 'Прямые вызовы', tone: 'direct' },
  { key: 'direct_failed', label: 'Ошибки прямых', tone: 'failed' },
]

export function StatusGraph({ stats }: { stats: Stats }) {
  const max = Math.max(1, ...ROWS.map((row) => stats[row.key]))
  const total = ROWS.slice(0, 6).reduce((sum, row) => sum + stats[row.key], 0)

  return (
    <div className="graph" role="img" aria-label="Распределение статусов">
      {ROWS.map((row) => {
        const value = stats[row.key]
        const width = `${(value / max) * 100}%`
        return (
          <div className="graph-row" key={row.key}>
            <span className="graph-label">{row.label}</span>
            <div className="graph-track">
              <div className={`graph-fill tone-${row.tone}`} style={{ width }} />
            </div>
            <span className="graph-value">{value.toLocaleString('ru-RU')}</span>
          </div>
        )
      })}
      <p className="muted graph-note">
        Сумма статусов задач: {total.toLocaleString('ru-RU')}. Значения взяты из текущей сводки сервера.
      </p>
    </div>
  )
}
