import { useState } from 'react'
import { Alert, Button, Dialog } from '@cofob2/design-system-react'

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
    <Dialog
      open
      title={title}
      description="Save this value now. You will only see it once."
      onOpenChange={(open) => {
        if (!open) onClose()
      }}
      footer={
        <>
          <Button type="button" variant="secondary" onClick={onClose}>
            Close
          </Button>
          <Button type="button" onClick={() => void copy()}>
            {copied ? 'Copied' : 'Copy'}
          </Button>
        </>
      }
    >
      <pre className="secret">{value}</pre>
      {copyError && <Alert tone="danger">{copyError}</Alert>}
    </Dialog>
  )
}
