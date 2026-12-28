import { useCallback, useEffect, useMemo, useState } from 'react'
import { Button } from '@cofob2/design-system-react'
import {
  ApiError,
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
  { id: 'overview', label: 'Overview' },
  { id: 'agents', label: 'Agents' },
  { id: 'jobs', label: 'Jobs' },
  { id: 'tokens', label: 'Tokens' },
  { id: 'invitations', label: 'Invitations' },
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
      if (err instanceof ApiError && err.status === 401) return
      setError(err instanceof Error ? err.message : 'Could not refresh the overview')
    }
  }, [])

  const refreshTokens = useCallback(async () => {
    try {
      setTokens(await fetchTokens())
      setTokensError('')
    } catch (err) {
      if (err instanceof ApiError && err.status === 401) return
      setTokensError(err instanceof Error ? err.message : 'Could not load tokens')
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
      if (err instanceof ApiError && err.status === 401) return
      setError(err instanceof Error ? err.message : 'Action failed')
    } finally {
      setBusy(false)
    }
  }

  async function onCancel(job: Job) {
    if (!window.confirm(`Cancel job ${job.id}?`)) return
    await runAction(() => cancelJob(job.id, job.app_id))
  }

  async function onDeleteAgent(agent: Agent) {
    if (!window.confirm(`Remove agent ${agent.name || agent.id}?`)) return
    await runAction(() => deleteAgent(agent.id))
  }

  async function onDeleteToken(token: TokenRecord) {
    if (!window.confirm(`Revoke token ${token.id}?`)) return
    await runAction(async () => {
      await deleteToken(token.id)
      await refreshTokens()
    })
  }

  async function onCreateInvitation() {
    await runAction(async () => {
      const invitation = await createInvitation()
      setSecret({ title: 'Invitation', value: invitation })
    })
  }

  async function onCreateToken(event: React.FormEvent) {
    event.preventDefault()
    const nextAppId = appId.trim()
    if (!nextAppId) {
      setError('Enter an application ID')
      return
    }
    if (scopes.length === 0) {
      setError('Select at least one scope')
      return
    }
    await runAction(async () => {
      const token = await createToken({
        app_id: nextAppId,
        scopes,
        models: splitList(modelsText),
        inboxes: splitList(inboxesText),
      })
      setSecret({ title: 'Access token', value: token })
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
      setError(err instanceof Error ? err.message : 'Could not sign out')
    } finally {
      setBusy(false)
    }
  }

  if (signedOut) {
    return (
      <main className="app">
        <h1>You have signed out of cfbrouter</h1>
        <a href="/auth/login">Sign in again</a>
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
          <h1>Admin</h1>
        </div>
        <div className="topbar-meta">
          <span className={stale ? 'pill pill-warn' : 'pill pill-ok'}>
            {overview ? (stale ? 'Out of date' : 'Up to date') : 'Loading'}
          </span>
          <span className="muted">
            {lastOk ? `Updated at ${formatClock(lastOk)}` : 'Waiting for the first update'}
          </span>
          <Button type="button" variant="secondary" onClick={() => void refreshVisible()} disabled={busy}>
            Refresh
          </Button>
          <Button type="button" variant="secondary" onClick={() => void onLogout()} disabled={busy}>
            Sign out
          </Button>
        </div>
      </header>

      <nav className="tabs" aria-label="Sections">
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
        <div className="banner banner-warn">The last refresh failed or the overview is more than 15 seconds old.</div>
      ) : null}

      {!overview && !error ? <p className="muted">Loading overview…</p> : null}

      {tab === 'overview' && overview ? (
        <section className="stack">
          <div className="cards">
            <StatCard label="Queued" value={stats.queued} />
            <StatCard label="Running" value={stats.running} />
            <StatCard label="Succeeded" value={stats.succeeded} />
            <StatCard label="Failed" value={stats.failed} />
            <StatCard label="Expired" value={stats.expired} />
            <StatCard label="Cancelled" value={stats.cancelled} />
            <StatCard label="Direct requests" value={stats.direct} />
            <StatCard label="Failed direct requests" value={stats.direct_failed} />
          </div>

          <div className="grid-2">
            <article className="panel">
              <h2>Analytics</h2>
              <dl className="metrics">
                <div>
                  <dt>Active and queued jobs</dt>
                  <dd>{queueLoad.toLocaleString('en-US')}</dd>
                </div>
                <div>
                  <dt>Finished jobs</dt>
                  <dd>{finished.toLocaleString('en-US')}</dd>
                </div>
                <div>
                  <dt>Success rate</dt>
                  <dd>{successRate === null ? '—' : formatPercent(successRate)}</dd>
                </div>
                <div>
                  <dt>Failure rate</dt>
                  <dd>{failRate === null ? '—' : formatPercent(failRate)}</dd>
                </div>
                <div>
                  <dt>Direct request failure rate</dt>
                  <dd>{directFailRate === null ? '—' : formatPercent(directFailRate)}</dd>
                </div>
                <div>
                  <dt>Idle agents</dt>
                  <dd>
                    {idleAgents.toLocaleString('en-US')} of {agents.length.toLocaleString('en-US')}
                  </dd>
                </div>
                <div>
                  <dt>Jobs in this sample</dt>
                  <dd>{jobs.length.toLocaleString('en-US')}</dd>
                </div>
              </dl>
            </article>
            <article className="panel">
              <h2>Status breakdown</h2>
              <StatusGraph stats={stats} />
            </article>
          </div>

          <div className="grid-3">
            <CountList title="Jobs by status" rows={jobsByStatus} mapLabel={statusLabel} />
            <CountList title="Jobs by model" rows={jobsByModel} />
            <CountList title="Jobs by operation" rows={jobsByOperation} />
          </div>

          <article className="panel">
            <h2>Recent jobs</h2>
            <JobsTable jobs={jobs.slice(0, 8)} busy={busy} onCancel={onCancel} />
          </article>
        </section>
      ) : null}

      {tab === 'agents' && overview ? (
        <section className="stack">
          {agents.length === 0 ? <p className="muted">No agents connected.</p> : null}
          {agents.map((agent) => (
            <article className="panel" key={agent.id}>
              <div className="panel-head">
                <div>
                  <h2>{agent.name || agent.id}</h2>
                  <p className="muted">{agent.id}</p>
                </div>
                <div className="row-actions">
                  <span className={agent.idle ? 'pill pill-ok' : 'pill pill-warn'}>
                    {agent.idle ? 'Idle' : 'Busy'}
                  </span>
                  <Button type="button" variant="danger" onClick={() => void onDeleteAgent(agent)} disabled={busy}>
                    Remove
                  </Button>
                </div>
              </div>
              {agent.reason ? <p>Reason · {agent.reason}</p> : <p className="muted">No reason provided.</p>}
              <p>
                Warm models{' '}
                {agent.warm.length ? agent.warm.join(', ') : 'None'}
              </p>
              {agent.profiles.length === 0 ? (
                <p className="muted">No profiles configured.</p>
              ) : (
                <div className="table-wrap">
                  <table>
                    <thead>
                      <tr>
                        <th>Profile</th>
                        <th>Model</th>
                        <th>Operation</th>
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
            <h2>Filters</h2>
            <div className="filters">
              <label>
                Search
                <input value={query} onChange={(event) => setQuery(event.target.value)} placeholder="ID, application, model" />
              </label>
              <label>
                Status
                <select value={statusFilter} onChange={(event) => setStatusFilter(event.target.value)}>
                  <option value="all">All</option>
                  {['accepted', 'queued', 'leased', 'running', 'succeeded', 'failed', 'expired', 'cancelled'].map((status) => (
                    <option key={status} value={status}>
                      {statusLabel(status)}
                    </option>
                  ))}
                </select>
              </label>
              <label>
                Model
                <select value={modelFilter} onChange={(event) => setModelFilter(event.target.value)}>
                  <option value="all">All</option>
                  {models.map((model) => (
                    <option key={model} value={model}>
                      {model}
                    </option>
                  ))}
                </select>
              </label>
              <label>
                Operation
                <select value={operationFilter} onChange={(event) => setOperationFilter(event.target.value)}>
                  <option value="all">All</option>
                  {operations.map((operation) => (
                    <option key={operation} value={operation}>
                      {operation}
                    </option>
                  ))}
                </select>
              </label>
            </div>
            <p className="muted">
              Showing {filteredJobs.length.toLocaleString('en-US')} of {jobs.length.toLocaleString('en-US')}
            </p>
          </article>
          <article className="panel">
            <h2>Jobs</h2>
            <JobsTable jobs={filteredJobs} busy={busy} onCancel={onCancel} />
          </article>
        </section>
      ) : null}

      {tab === 'tokens' ? (
        <section className="stack">
          <article className="panel">
            <h2>New token</h2>
            <form className="form" onSubmit={(event) => void onCreateToken(event)}>
              <label>
                Application
                <input value={appId} onChange={(event) => setAppId(event.target.value)} autoComplete="off" />
              </label>
              <fieldset>
                <legend>Scopes</legend>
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
                Models
                <input
                  value={modelsText}
                  onChange={(event) => setModelsText(event.target.value)}
                  placeholder="Comma-separated model IDs"
                />
              </label>
              <label>
                Inboxes
                <input
                  value={inboxesText}
                  onChange={(event) => setInboxesText(event.target.value)}
                  placeholder="Comma-separated names"
                />
              </label>
              <Button type="submit" variant="primary" disabled={busy}>
                Create token
              </Button>
            </form>
          </article>
          <article className="panel">
            <h2>Issued tokens</h2>
            {tokensError ? <p className="error-text">{tokensError}</p> : null}
            {tokens === null && !tokensError ? <p className="muted">Loading tokens…</p> : null}
            {tokens && tokens.length === 0 ? <p className="muted">No tokens yet.</p> : null}
            {tokens && tokens.length > 0 ? (
              <div className="table-wrap">
                <table>
                  <thead>
                    <tr>
                      <th>ID</th>
                      <th>Application</th>
                      <th>Scopes</th>
                      <th>Models</th>
                      <th>Inboxes</th>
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
                            Revoke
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
            <h2>Agent invitation</h2>
            <p>Create a single-use invitation. The code appears once and your browser will not save it.</p>
            <Button type="button" variant="primary" onClick={() => void onCreateInvitation()} disabled={busy}>
              Create invitation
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
      <strong>{value.toLocaleString('en-US')}</strong>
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
        <p className="muted">No data for these jobs.</p>
      ) : (
        <ul className="count-list">
          {rows.map(([key, value]) => (
            <li key={key}>
              <span>{mapLabel ? mapLabel(key) : key}</span>
              <strong>{value.toLocaleString('en-US')}</strong>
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
  if (jobs.length === 0) return <p className="muted">No jobs found.</p>
  return (
    <div className="table-wrap">
      <table>
        <thead>
          <tr>
            <th>Job</th>
            <th>Application</th>
            <th>Status</th>
            <th>Model</th>
            <th>Operation</th>
            <th>Submitted</th>
            <th>Attempts</th>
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
                    Cancel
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
  return [...new Set(values.filter(Boolean))].sort((a, b) => a.localeCompare(b, 'en'))
}
