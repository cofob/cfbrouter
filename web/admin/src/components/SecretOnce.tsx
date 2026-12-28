import { useState } from 'react'
import { Button } from '@cofob2/design-system-react'

type SecretOnceProps = {
  title: string
  value: string
  onClose: () => void
}

export function SecretOnce({ title, value, onClose }: SecretOnceProps) {
  const [copied, setCopied] = useState(false)
  const [copyError, setCopyError] = useState('')

  async function copy() {
    try {
      await navigator.clipboard.writeText(value)
      setCopied(true)
      setCopyError('')
    } catch {
      setCopyError('Could not copy. Select the value and copy it manually.')
    }
  }

  return (
    <div className="modal-backdrop" role="presentation" onClick={onClose}>
      <div
        className="modal"
        role="dialog"
        aria-modal="true"
        aria-labelledby="secret-title"
        onClick={(event) => event.stopPropagation()}
      >
        <h2 id="secret-title">{title}</h2>
        <p className="warn">Save this value now. You will only see it once.</p>
        <pre className="secret">{value}</pre>
        {copyError ? <p className="error-text">{copyError}</p> : null}
        <div className="row-actions">
          <Button type="button" variant="primary" onClick={() => void copy()}>
            {copied ? 'Copied' : 'Copy'}
          </Button>
          <Button type="button" variant="secondary" onClick={onClose}>
            Close
          </Button>
        </div>
      </div>
    </div>
  )
}
