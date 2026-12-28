import { useCallback, useEffect, useMemo, useState } from 'react'
import {
  Alert,
  Badge,
  Button,
  Card,
  CheckboxGroup,
  Dialog,
  Heading,
  Select,
  Stat,
  StatusIndicator,
  Table,
  Tabs,
  TextField,
  ThemeToggle,
  type Tone,
} from '@cofob2/design-system-react'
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

const JOB_TONES: Record<string, Tone> = {
  queued: 'info',
  running: 'accent',
  succeeded: 'success',
  failed: 'danger',
  expired: 'warning',
}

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
  const [confirmation, setConfirmation] = useState<{
    title: string
    label: string
    run: () => Promise<void>
  } | null>(null)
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

  function onCancel(job: Job) {
    setConfirmation({
      title: `Cancel job ${job.id}?`,
      label: 'Cancel job',
      run: () => cancelJob(job.id, job.app_id),
    })
  }

  function onDeleteAgent(agent: Agent) {
    setConfirmation({
      title: `Remove agent ${agent.name || agent.id}?`,
      label: 'Remove',
      run: () => deleteAgent(agent.id),
    })
  }

  function onDeleteToken(token: TokenRecord) {
    setConfirmation({ title: `Revoke token ${token.id}?`, label: 'Revoke', run: () => deleteToken(token.id) })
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
        <Heading level={1}>You have signed out of cfbrouter</Heading>
        <a href="/auth/login">Sign in again</a>
      </main>
    )
  }

  const sections: Record<TabId, React.ReactNode> = {
    overview: overview && (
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
          <Card className="panel">
            <Heading level={2} size="md">
              Analytics
            </Heading>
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
          </Card>
          <Card className="panel">
            <Heading level={2} size="md">
              Status breakdown
            </Heading>
            <StatusGraph stats={stats} />
          </Card>
        </div>

        <div className="grid-3">
          <CountList title="Jobs by status" rows={jobsByStatus} mapLabel={statusLabel} />
          <CountList title="Jobs by model" rows={jobsByModel} />
          <CountList title="Jobs by operation" rows={jobsByOperation} />
        </div>

        <Card className="panel">
          <Heading level={2} size="md">
            Recent jobs
          </Heading>
          <JobsTable jobs={jobs.slice(0, 8)} busy={busy} onCancel={onCancel} />
        </Card>
      </section>
    ),
    agents: overview && (
      <section className="stack">
        {agents.length === 0 ? <p className="muted">No agents connected.</p> : null}
        {agents.map((agent) => (
          <Card className="panel" key={agent.id}>
            <div className="panel-head">
              <div>
                <Heading level={2} size="md">
                  {agent.name || agent.id}
                </Heading>
                <p className="muted">{agent.id}</p>
              </div>
              <div className="row-actions">
                <StatusIndicator tone={agent.idle ? 'success' : 'warning'}>
                  {agent.idle ? 'Idle' : 'Busy'}
                </StatusIndicator>
                <Button
                  type="button"
                  variant="danger"
                  onClick={() => void onDeleteAgent(agent)}
                  disabled={busy}
                >
                  Remove
                </Button>
              </div>
            </div>
            {agent.reason ? <p>Reason · {agent.reason}</p> : <p className="muted">No reason provided.</p>}
            <p>Warm models {agent.warm.length ? agent.warm.join(', ') : 'None'}</p>
            {agent.profiles.length === 0 ? (
              <p className="muted">No profiles configured.</p>
            ) : (
              <Table label="Agent profiles" headerTone="muted" verticalAlign="middle">
                <thead>
                  <tr>
                    <th scope="col">Profile</th>
                    <th scope="col">Model</th>
                    <th scope="col">Operation</th>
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
              </Table>
            )}
          </Card>
        ))}
      </section>
    ),
    jobs: overview && (
      <section className="stack">
        <Card className="panel">
          <Heading level={2} size="md">
            Filters
          </Heading>
          <div className="filters">
            <TextField
              label="Search"
              value={query}
              onChange={(event) => setQuery(event.target.value)}
              placeholder="ID, application, model"
            />
            <Select
              label="Status"
              value={statusFilter}
              onChange={(event) => setStatusFilter(event.target.value)}
            >
              <option value="all">All</option>
              {['accepted', 'queued', 'leased', 'running', 'succeeded', 'failed', 'expired', 'cancelled'].map(
                (status) => (
                  <option key={status} value={status}>
                    {statusLabel(status)}
                  </option>
                ),
              )}
            </Select>
            <Select
              label="Model"
              value={modelFilter}
              onChange={(event) => setModelFilter(event.target.value)}
            >
              <option value="all">All</option>
              {models.map((model) => (
                <option key={model} value={model}>
                  {model}
                </option>
              ))}
            </Select>
            <Select
              label="Operation"
              value={operationFilter}
              onChange={(event) => setOperationFilter(event.target.value)}
            >
              <option value="all">All</option>
              {operations.map((operation) => (
                <option key={operation} value={operation}>
                  {operation}
                </option>
              ))}
            </Select>
          </div>
          <p className="muted">
            Showing {filteredJobs.length.toLocaleString('en-US')} of {jobs.length.toLocaleString('en-US')}
          </p>
        </Card>
        <Card className="panel">
          <Heading level={2} size="md">
            Jobs
          </Heading>
          <JobsTable jobs={filteredJobs} busy={busy} onCancel={onCancel} />
        </Card>
      </section>
    ),
    tokens: (
      <section className="stack">
        <Card className="panel">
          <Heading level={2} size="md">
            New token
          </Heading>
          <form className="form" onSubmit={(event) => void onCreateToken(event)}>
            <TextField
              label="Application"
              value={appId}
              onChange={(event) => setAppId(event.target.value)}
              autoComplete="off"
            />
            <CheckboxGroup
              name="scopes"
              label="Scopes"
              value={scopes}
              onValueChange={setScopes}
              minColumnWidth="14rem"
              options={TOKEN_SCOPES.map((scope) => ({
                value: scope.id,
                label: scope.label,
                description: scope.id,
              }))}
            />
            <TextField
              label="Models"
              value={modelsText}
              onChange={(event) => setModelsText(event.target.value)}
              placeholder="Comma-separated model IDs"
            />
            <TextField
              label="Inboxes"
              value={inboxesText}
              onChange={(event) => setInboxesText(event.target.value)}
              placeholder="Comma-separated names"
            />
            <Button type="submit" variant="primary" disabled={busy}>
              Create token
            </Button>
          </form>
        </Card>
        <Card className="panel">
          <Heading level={2} size="md">
            Issued tokens
          </Heading>
          {tokensError ? <Alert tone="danger">{tokensError}</Alert> : null}
          {tokens === null && !tokensError ? <p className="muted">Loading tokens…</p> : null}
          {tokens && tokens.length === 0 ? <p className="muted">No tokens yet.</p> : null}
          {tokens && tokens.length > 0 ? (
            <Table label="Issued tokens" headerTone="muted" verticalAlign="middle">
              <thead>
                <tr>
                  <th scope="col">ID</th>
                  <th scope="col">Application</th>
                  <th scope="col">Scopes</th>
                  <th scope="col">Models</th>
                  <th scope="col">Inboxes</th>
                  <th scope="col"></th>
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
                      <Button
                        type="button"
                        variant="danger"
                        onClick={() => void onDeleteToken(token)}
                        disabled={busy}
                      >
                        Revoke
                      </Button>
                    </td>
                  </tr>
                ))}
              </tbody>
            </Table>
          ) : null}
        </Card>
      </section>
    ),
    invitations: (
      <section className="stack">
        <Card className="panel">
          <Heading level={2} size="md">
            Agent invitation
          </Heading>
          <p>Create a single-use invitation. The code appears once and your browser will not save it.</p>
          <Button type="button" variant="primary" onClick={() => void onCreateInvitation()} disabled={busy}>
            Create invitation
          </Button>
        </Card>
      </section>
    ),
  }

  return (
    <div className="app">
      <header className="topbar">
        <Heading level={1} size="xl">
          cfbrouter
        </Heading>
        <div className="topbar-meta">
          <StatusIndicator tone={stale ? 'warning' : 'success'}>
            {overview ? (stale ? 'Out of date' : 'Up to date') : 'Loading'}
          </StatusIndicator>
          <span className="muted">
            {lastOk ? `Updated at ${formatClock(lastOk)}` : 'Waiting for the first update'}
          </span>
          <ThemeToggle />
          <Button type="button" variant="secondary" onClick={() => void refreshVisible()} disabled={busy}>
            Refresh
          </Button>
          <Button type="button" variant="secondary" onClick={() => void onLogout()} disabled={busy}>
            Sign out
          </Button>
        </div>
      </header>

      {error ? <Alert tone="danger">{error}</Alert> : null}
      {stale && overview ? (
        <Alert tone="warning">The last refresh failed or the overview is more than 15 seconds old.</Alert>
      ) : null}

      {!overview && !error ? <p className="muted">Loading overview…</p> : null}

      <Tabs
        label="Sections"
        value={tab}
        onValueChange={(value) => setTab(value as TabId)}
        items={TABS.map((item) => ({ ...item, content: item.id === tab ? sections[tab] : null }))}
      />
      {confirmation && (
        <Dialog
          open
          title={confirmation.title}
          onOpenChange={(open) => {
            if (!open) setConfirmation(null)
          }}
          footer={
            <>
              <Button variant="secondary" onClick={() => setConfirmation(null)}>
                Go back
              </Button>
              <Button
                variant="danger"
                onClick={() => {
                  setConfirmation(null)
                  void runAction(confirmation.run)
                }}
              >
                {confirmation.label}
              </Button>
            </>
          }
        />
      )}
      {secret ? (
        <SecretOnce title={secret.title} value={secret.value} onClose={() => setSecret(null)} />
      ) : null}
    </div>
  )
}

function StatCard({ label, value }: { label: string; value: number }) {
  return (
    <Card padding="md">
      <Stat label={label} value={value.toLocaleString('en-US')} />
    </Card>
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
    <Card className="panel">
      <Heading level={2} size="md">
        {title}
      </Heading>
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
    </Card>
  )
}

function JobsTable({ jobs, busy, onCancel }: { jobs: Job[]; busy: boolean; onCancel: (job: Job) => void }) {
  if (jobs.length === 0) return <p className="muted">No jobs found.</p>
  return (
    <Table label="Jobs" headerTone="muted" verticalAlign="middle">
      <thead>
        <tr>
          <th scope="col">Job</th>
          <th scope="col">Application</th>
          <th scope="col">Status</th>
          <th scope="col">Model</th>
          <th scope="col">Operation</th>
          <th scope="col">Submitted</th>
          <th scope="col">Attempts</th>
          <th scope="col"></th>
        </tr>
      </thead>
      <tbody>
        {jobs.map((job) => (
          <tr key={JSON.stringify([job.app_id, job.id])}>
            <td>{job.id}</td>
            <td>{job.app_id}</td>
            <td>
              <Badge tone={JOB_TONES[job.status]}>{statusLabel(job.status)}</Badge>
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
    </Table>
  )
}

function uniqueSorted(values: string[]): string[] {
  return [...new Set(values.filter(Boolean))].sort((a, b) => a.localeCompare(b, 'en'))
}
