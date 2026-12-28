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
      setCopyError('Не удалось скопировать. Выделите значение вручную.')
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
        <p className="warn">Значение показывается один раз. Сохраните его сейчас: повторно сервер его не отдаст.</p>
        <pre className="secret">{value}</pre>
        {copyError ? <p className="error-text">{copyError}</p> : null}
        <div className="row-actions">
          <Button type="button" variant="primary" onClick={() => void copy()}>
            {copied ? 'Скопировано' : 'Скопировать'}
          </Button>
          <Button type="button" variant="secondary" onClick={onClose}>
            Закрыть
          </Button>
        </div>
      </div>
    </div>
  )
}
