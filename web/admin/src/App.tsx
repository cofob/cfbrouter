import { useCallback, useEffect, useMemo, useState } from 'react'
import { Button } from '@cofob2/design-system-react'
import {
  cancelJob,
  createInvitation,
  createToken,
  deleteAgent,
  deleteToken,
  fetchOverview,
  fetchTokens,
  logout,
} from './api'
import { SecretOnce } from './components/SecretOnce'
import { StatusGraph } from './components/StatusGraph'
import { countBy, formatClock, formatPercent, formatTime, splitList, statusLabel } from './format'
import {
  EMPTY_STATS,
  TOKEN_SCOPES,
  type Agent,
  type Job,
  type Overview,
  type TabId,
  type TokenRecord,
} from './types'

const REFRESH_MS = 5000
const STALE_MS = 15000

const TABS: Array<{ id: TabId; label: string }> = [
  { id: 'overview', label: 'Обзор' },
  { id: 'agents', label: 'Агенты' },
  { id: 'jobs', label: 'Задачи' },
  { id: 'tokens', label: 'Токены' },
  { id: 'invitations', label: 'Приглашения' },
]

const CANCELLABLE = new Set(['accepted', 'queued', 'leased', 'running'])

type SecretState = { title: string; value: string } | null

export function App() {
  const [tab, setTab] = useState<TabId>('overview')
  const [overview, setOverview] = useState<Overview | null>(null)
  const [tokens, setTokens] = useState<TokenRecord[] | null>(null)
  const [error, setError] = useState('')
  const [tokensError, setTokensError] = useState('')
  const [lastOk, setLastOk] = useState<number | null>(null)
  const [now, setNow] = useState(() => Date.now())
  const [signedOut, setSignedOut] = useState(false)
  const [busy, setBusy] = useState(false)
  const [secret, setSecret] = useState<SecretState>(null)
  const [statusFilter, setStatusFilter] = useState('all')
  const [modelFilter, setModelFilter] = useState('all')
  const [operationFilter, setOperationFilter] = useState('all')
  const [query, setQuery] = useState('')
  const [appId, setAppId] = useState('')
  const [scopes, setScopes] = useState<string[]>(['jobs:submit', 'jobs:read'])
  const [modelsText, setModelsText] = useState('')
  const [inboxesText, setInboxesText] = useState('')

  const refreshOverview = useCallback(async () => {
    try {
      const next = await fetchOverview()
      setOverview(next)
      setLastOk(Date.now())
      setError('')
    } catch (err) {
      if (err instanceof Error && err.message === 'Требуется вход') return
      setError(err instanceof Error ? err.message : 'Не удалось обновить сводку')
    }
  }, [])

  const refreshTokens = useCallback(async () => {
    try {
      setTokens(await fetchTokens())
      setTokensError('')
    } catch (err) {
      if (err instanceof Error && err.message === 'Требуется вход') return
      setTokensError(err instanceof Error ? err.message : 'Не удалось загрузить токены')
    }
  }, [])

  const refreshVisible = useCallback(async () => {
    if (document.visibilityState !== 'visible') return
    await refreshOverview()
    if (tab === 'tokens') await refreshTokens()
  }, [refreshOverview, refreshTokens, tab])

  useEffect(() => {
    if (signedOut) return
    void refreshVisible()
    const timer = window.setInterval(() => {
      setNow(Date.now())
      void refreshVisible()
    }, REFRESH_MS)
    const onVisible = () => {
      setNow(Date.now())
      if (document.visibilityState === 'visible') void refreshVisible()
    }
    document.addEventListener('visibilitychange', onVisible)
    return () => {
      window.clearInterval(timer)
      document.removeEventListener('visibilitychange', onVisible)
    }
  }, [refreshVisible, signedOut])

  const stale = lastOk === null || now - lastOk > STALE_MS || Boolean(error && overview)
  const stats = overview?.stats ?? EMPTY_STATS
  const jobs = overview?.jobs ?? []
  const agents = overview?.agents ?? []

  const models = useMemo(() => uniqueSorted(jobs.map((job) => job.model)), [jobs])
  const operations = useMemo(() => uniqueSorted(jobs.map((job) => job.operation)), [jobs])

  const filteredJobs = useMemo(() => {
    const needle = query.trim().toLowerCase()
    return jobs.filter((job) => {
      if (statusFilter !== 'all' && job.status !== statusFilter) return false
      if (modelFilter !== 'all' && job.model !== modelFilter) return false
      if (operationFilter !== 'all' && job.operation !== operationFilter) return false
      if (!needle) return true
      return [job.id, job.app_id, job.model, job.operation, job.status].some((value) =>
        value.toLowerCase().includes(needle),
      )
    })
  }, [jobs, statusFilter, modelFilter, operationFilter, query])

  const jobsByModel = useMemo(() => countBy(jobs, (job) => job.model), [jobs])
  const jobsByOperation = useMemo(() => countBy(jobs, (job) => job.operation), [jobs])
  const jobsByStatus = useMemo(() => countBy(jobs, (job) => job.status), [jobs])

  const finished = stats.succeeded + stats.failed + stats.expired + stats.cancelled
  const successRate = finished > 0 ? stats.succeeded / finished : null
  const failRate = finished > 0 ? stats.failed / finished : null
  const queueLoad = stats.queued + stats.running
  const directFailRate =
    stats.direct > 0 && stats.direct_failed <= stats.direct ? stats.direct_failed / stats.direct : null
  const idleAgents = agents.filter((agent) => agent.idle).length

  async function runAction(action: () => Promise<void>) {
    setBusy(true)
    try {
      await action()
      await refreshOverview()
      if (tab === 'tokens') await refreshTokens()
    } catch (err) {
      if (err instanceof Error && err.message === 'Требуется вход') return
      setError(err instanceof Error ? err.message : 'Действие не выполнено')
    } finally {
      setBusy(false)
    }
  }

  async function onCancel(job: Job) {
    if (!window.confirm(`Отменить задачу ${job.id}?`)) return
    await runAction(() => cancelJob(job.id, job.app_id))
  }

  async function onDeleteAgent(agent: Agent) {
    if (!window.confirm(`Удалить агента ${agent.name || agent.id}?`)) return
    await runAction(() => deleteAgent(agent.id))
  }

  async function onDeleteToken(token: TokenRecord) {
    if (!window.confirm(`Отозвать токен ${token.id}?`)) return
    await runAction(async () => {
      await deleteToken(token.id)
      await refreshTokens()
    })
  }

  async function onCreateInvitation() {
    await runAction(async () => {
      const invitation = await createInvitation()
      setSecret({ title: 'Приглашение', value: invitation })
    })
  }

  async function onCreateToken(event: React.FormEvent) {
    event.preventDefault()
    const nextAppId = appId.trim()
    if (!nextAppId) {
      setError('Укажите идентификатор приложения')
      return
    }
    if (scopes.length === 0) {
      setError('Выберите хотя бы одну область доступа')
      return
    }
    await runAction(async () => {
      const token = await createToken({
        app_id: nextAppId,
        scopes,
        models: splitList(modelsText),
        inboxes: splitList(inboxesText),
      })
      setSecret({ title: 'Токен доступа', value: token })
      setAppId('')
      setModelsText('')
      setInboxesText('')
      await refreshTokens()
    })
  }

  async function onLogout() {
    setBusy(true)
    try {
      await logout()
      setSecret(null)
      setOverview(null)
      setTokens(null)
      setSignedOut(true)
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Не удалось выйти из аккаунта')
    } finally {
      setBusy(false)
    }
  }

  if (signedOut) {
    return (
      <main className="app">
        <h1>Сеанс cfbrouter завершён</h1>
        <a href="/auth/login">Войти снова</a>
      </main>
    )
  }

  function toggleScope(id: string) {
    setScopes((current) => (current.includes(id) ? current.filter((item) => item !== id) : [...current, id]))
  }

  return (
    <div className="app">
      <header className="topbar">
        <div>
          <p className="eyebrow">cfbrouter</p>
          <h1>Админка</h1>
        </div>
        <div className="topbar-meta">
          <span className={stale ? 'pill pill-warn' : 'pill pill-ok'}>
            {overview ? (stale ? 'Данные устарели' : 'Данные актуальны') : 'Загрузка'}
          </span>
          <span className="muted">
            {lastOk ? `Обновлено в ${formatClock(lastOk)}` : 'Ещё не обновлялось'}
          </span>
          <Button type="button" variant="secondary" onClick={() => void refreshVisible()} disabled={busy}>
            Обновить
          </Button>
          <Button type="button" variant="secondary" onClick={() => void onLogout()} disabled={busy}>
            Выйти
          </Button>
        </div>
      </header>

      <nav className="tabs" aria-label="Разделы">
        {TABS.map((item) => (
          <button
            key={item.id}
            type="button"
            className={tab === item.id ? 'tab tab-active' : 'tab'}
            onClick={() => setTab(item.id)}
          >
            {item.label}
          </button>
        ))}
      </nav>

      {error ? <div className="banner banner-error">{error}</div> : null}
      {stale && overview ? (
        <div className="banner banner-warn">Сводка не обновлялась больше 15 секунд или последний запрос завершился ошибкой.</div>
      ) : null}

      {!overview && !error ? <p className="muted">Загрузка сводки…</p> : null}

      {tab === 'overview' && overview ? (
        <section className="stack">
          <div className="cards">
            <StatCard label="В очереди" value={stats.queued} />
            <StatCard label="Выполняется" value={stats.running} />
            <StatCard label="Успешно" value={stats.succeeded} />
            <StatCard label="Ошибки" value={stats.failed} />
            <StatCard label="Истекло" value={stats.expired} />
            <StatCard label="Отменено" value={stats.cancelled} />
            <StatCard label="Прямые вызовы" value={stats.direct} />
            <StatCard label="Ошибки прямых" value={stats.direct_failed} />
          </div>

          <div className="grid-2">
            <article className="panel">
              <h2>Аналитика</h2>
              <dl className="metrics">
                <div>
                  <dt>Нагрузка очереди</dt>
                  <dd>{queueLoad.toLocaleString('ru-RU')}</dd>
                </div>
                <div>
                  <dt>Завершённые задачи</dt>
                  <dd>{finished.toLocaleString('ru-RU')}</dd>
                </div>
                <div>
                  <dt>Доля успешных</dt>
                  <dd>{successRate === null ? '—' : formatPercent(successRate)}</dd>
                </div>
                <div>
                  <dt>Доля ошибок</dt>
                  <dd>{failRate === null ? '—' : formatPercent(failRate)}</dd>
                </div>
                <div>
                  <dt>Доля ошибок прямых вызовов</dt>
                  <dd>{directFailRate === null ? '—' : formatPercent(directFailRate)}</dd>
                </div>
                <div>
                  <dt>Свободные агенты</dt>
                  <dd>
                    {idleAgents.toLocaleString('ru-RU')} из {agents.length.toLocaleString('ru-RU')}
                  </dd>
                </div>
                <div>
                  <dt>Задач в текущей выборке</dt>
                  <dd>{jobs.length.toLocaleString('ru-RU')}</dd>
                </div>
              </dl>
            </article>
            <article className="panel">
              <h2>График статусов</h2>
              <StatusGraph stats={stats} />
            </article>
          </div>

          <div className="grid-3">
            <CountList title="Задачи по статусам" rows={jobsByStatus} mapLabel={statusLabel} />
            <CountList title="Задачи по моделям" rows={jobsByModel} />
            <CountList title="Задачи по операциям" rows={jobsByOperation} />
          </div>

          <article className="panel">
            <h2>Последние задачи</h2>
            <JobsTable jobs={jobs.slice(0, 8)} busy={busy} onCancel={onCancel} />
          </article>
        </section>
      ) : null}

      {tab === 'agents' && overview ? (
        <section className="stack">
          {agents.length === 0 ? <p className="muted">Агенты не подключены.</p> : null}
          {agents.map((agent) => (
            <article className="panel" key={agent.id}>
              <div className="panel-head">
                <div>
                  <h2>{agent.name || agent.id}</h2>
                  <p className="muted">{agent.id}</p>
                </div>
                <div className="row-actions">
                  <span className={agent.idle ? 'pill pill-ok' : 'pill pill-warn'}>
                    {agent.idle ? 'Свободен' : 'Занят'}
                  </span>
                  <Button type="button" variant="danger" onClick={() => void onDeleteAgent(agent)} disabled={busy}>
                    Удалить
                  </Button>
                </div>
              </div>
              {agent.reason ? <p>Причина: {agent.reason}</p> : <p className="muted">Причина не указана.</p>}
              <p>
                Прогретые модели:{' '}
                {agent.warm.length ? agent.warm.join(', ') : 'нет'}
              </p>
              {agent.profiles.length === 0 ? (
                <p className="muted">Профили не заданы.</p>
              ) : (
                <div className="table-wrap">
                  <table>
                    <thead>
                      <tr>
                        <th>Профиль</th>
                        <th>Модель</th>
                        <th>Операция</th>
                      </tr>
                    </thead>
                    <tbody>
                      {agent.profiles.map((profile) => (
                        <tr key={profile.id}>
                          <td>{profile.id}</td>
                          <td>{profile.model}</td>
                          <td>{profile.operation}</td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </div>
              )}
            </article>
          ))}
        </section>
      ) : null}

      {tab === 'jobs' && overview ? (
        <section className="stack">
          <article className="panel">
            <h2>Фильтры</h2>
            <div className="filters">
              <label>
                Поиск
                <input value={query} onChange={(event) => setQuery(event.target.value)} placeholder="id, приложение, модель" />
              </label>
              <label>
                Статус
                <select value={statusFilter} onChange={(event) => setStatusFilter(event.target.value)}>
                  <option value="all">Все</option>
                  {['accepted', 'queued', 'leased', 'running', 'succeeded', 'failed', 'expired', 'cancelled'].map((status) => (
                    <option key={status} value={status}>
                      {statusLabel(status)}
                    </option>
                  ))}
                </select>
              </label>
              <label>
                Модель
                <select value={modelFilter} onChange={(event) => setModelFilter(event.target.value)}>
                  <option value="all">Все</option>
                  {models.map((model) => (
                    <option key={model} value={model}>
                      {model}
                    </option>
                  ))}
                </select>
              </label>
              <label>
                Операция
                <select value={operationFilter} onChange={(event) => setOperationFilter(event.target.value)}>
                  <option value="all">Все</option>
                  {operations.map((operation) => (
                    <option key={operation} value={operation}>
                      {operation}
                    </option>
                  ))}
                </select>
              </label>
            </div>
            <p className="muted">
              Показано {filteredJobs.length.toLocaleString('ru-RU')} из {jobs.length.toLocaleString('ru-RU')}
            </p>
          </article>
          <article className="panel">
            <h2>Задачи</h2>
            <JobsTable jobs={filteredJobs} busy={busy} onCancel={onCancel} />
          </article>
        </section>
      ) : null}

      {tab === 'tokens' ? (
        <section className="stack">
          <article className="panel">
            <h2>Новый токен</h2>
            <form className="form" onSubmit={(event) => void onCreateToken(event)}>
              <label>
                Приложение
                <input value={appId} onChange={(event) => setAppId(event.target.value)} autoComplete="off" />
              </label>
              <fieldset>
                <legend>Области доступа</legend>
                <div className="checks">
                  {TOKEN_SCOPES.map((scope) => (
                    <label key={scope.id} className="check">
                      <input
                        type="checkbox"
                        checked={scopes.includes(scope.id)}
                        onChange={() => toggleScope(scope.id)}
                      />
                      <span>
                        {scope.label} <code>{scope.id}</code>
                      </span>
                    </label>
                  ))}
                </div>
              </fieldset>
              <label>
                Модели
                <input
                  value={modelsText}
                  onChange={(event) => setModelsText(event.target.value)}
                  placeholder="через запятую, пусто — без ограничения в форме"
                />
              </label>
              <label>
                Входящие
                <input
                  value={inboxesText}
                  onChange={(event) => setInboxesText(event.target.value)}
                  placeholder="через запятую"
                />
              </label>
              <Button type="submit" variant="primary" disabled={busy}>
                Создать токен
              </Button>
            </form>
          </article>
          <article className="panel">
            <h2>Выданные токены</h2>
            {tokensError ? <p className="error-text">{tokensError}</p> : null}
            {tokens === null && !tokensError ? <p className="muted">Загрузка токенов…</p> : null}
            {tokens && tokens.length === 0 ? <p className="muted">Токенов нет.</p> : null}
            {tokens && tokens.length > 0 ? (
              <div className="table-wrap">
                <table>
                  <thead>
                    <tr>
                      <th>Идентификатор</th>
                      <th>Приложение</th>
                      <th>Области</th>
                      <th>Модели</th>
                      <th>Входящие</th>
                      <th></th>
                    </tr>
                  </thead>
                  <tbody>
                    {tokens.map((token) => (
                      <tr key={token.id}>
                        <td>{token.id}</td>
                        <td>{token.app_id}</td>
                        <td>{token.scopes.join(', ') || '—'}</td>
                        <td>{token.models.join(', ') || '—'}</td>
                        <td>{token.inboxes.join(', ') || '—'}</td>
                        <td>
                          <Button type="button" variant="danger" onClick={() => void onDeleteToken(token)} disabled={busy}>
                            Отозвать
                          </Button>
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            ) : null}
          </article>
        </section>
      ) : null}

      {tab === 'invitations' ? (
        <section className="stack">
          <article className="panel">
            <h2>Приглашение агента</h2>
            <p>Создайте одноразовое приглашение. Код появится один раз и не сохраняется в браузере.</p>
            <Button type="button" variant="primary" onClick={() => void onCreateInvitation()} disabled={busy}>
              Создать приглашение
            </Button>
          </article>
        </section>
      ) : null}

      {secret ? <SecretOnce title={secret.title} value={secret.value} onClose={() => setSecret(null)} /> : null}
    </div>
  )
}

function StatCard({ label, value }: { label: string; value: number }) {
  return (
    <article className="card">
      <p className="muted">{label}</p>
      <strong>{value.toLocaleString('ru-RU')}</strong>
    </article>
  )
}

function CountList({
  title,
  rows,
  mapLabel,
}: {
  title: string
  rows: Array<[string, number]>
  mapLabel?: (value: string) => string
}) {
  return (
    <article className="panel">
      <h2>{title}</h2>
      {rows.length === 0 ? (
        <p className="muted">Нет данных в текущей выборке задач.</p>
      ) : (
        <ul className="count-list">
          {rows.map(([key, value]) => (
            <li key={key}>
              <span>{mapLabel ? mapLabel(key) : key}</span>
              <strong>{value.toLocaleString('ru-RU')}</strong>
            </li>
          ))}
        </ul>
      )}
    </article>
  )
}

function JobsTable({
  jobs,
  busy,
  onCancel,
}: {
  jobs: Job[]
  busy: boolean
  onCancel: (job: Job) => Promise<void>
}) {
  if (jobs.length === 0) return <p className="muted">Задач нет.</p>
  return (
    <div className="table-wrap">
      <table>
        <thead>
          <tr>
            <th>Задача</th>
            <th>Приложение</th>
            <th>Статус</th>
            <th>Модель</th>
            <th>Операция</th>
            <th>Принята</th>
            <th>Попытки</th>
            <th></th>
          </tr>
        </thead>
        <tbody>
          {jobs.map((job) => (
            <tr key={JSON.stringify([job.app_id, job.id])}>
              <td>{job.id}</td>
              <td>{job.app_id}</td>
              <td>
                <span className={`status status-${job.status}`}>{statusLabel(job.status)}</span>
              </td>
              <td>{job.model}</td>
              <td>{job.operation}</td>
              <td>{formatTime(job.accepted_at)}</td>
              <td>{job.attempts}</td>
              <td>
                {CANCELLABLE.has(job.status) ? (
                  <Button type="button" variant="secondary" onClick={() => void onCancel(job)} disabled={busy}>
                    Отменить
                  </Button>
                ) : (
                  '—'
                )}
              </td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  )
}

function uniqueSorted(values: string[]): string[] {
  return [...new Set(values.filter(Boolean))].sort((a, b) => a.localeCompare(b, 'ru'))
}
