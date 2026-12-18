import { useQuery } from '@tanstack/react-query'
import { useEffect, useRef } from 'react'
import { useTranslation } from 'react-i18next'
import { toast } from 'sonner'

import { queries } from '@/shared/api'
import { Button, Progress } from '@/shared/ui'
import { batchMessage, batchPhase, type DocumentBatch } from './documentBatch'

export function DocumentBatchProgress({
  batch,
  dismiss,
  fallbackFocus,
  refresh,
}: Readonly<{
  batch: DocumentBatch
  dismiss: (id: string) => void
  fallbackFocus: () => HTMLElement | null
  refresh: () => Promise<void>
}>) {
  const { t } = useTranslation()
  const { id } = batch
  const query = useQuery({
    ...queries.getAsyncOperationOptions({ path: { operationId: id } }),
    enabled: batch.kind !== 'cancel',
    refetchInterval: ({ state }) =>
      state.status === 'error' || batchPhase(batch, state.data) !== 'pending' ? false : 2000,
    refetchOnReconnect: false,
  })
  const { level, title, description, settled } = batchMessage(batch, query.data, t)
  const notified = useRef(false)
  useEffect(() => {
    if (level === 'pending' || notified.current) return
    notified.current = true
    toast[level](title, { description })
    if (batch.kind !== 'cancel') {
      void refresh().catch(() => toast.warning(t('documents.commandRefreshFailed')))
    }
  }, [batch.kind, description, level, refresh, t, title])
  useEffect(() => {
    if (level !== 'success') return
    const timer = window.setTimeout(() => dismiss(id), 4000)
    return () => window.clearTimeout(timer)
  }, [dismiss, id, level])

  const unavailable = query.isError || query.isPaused
  return (
    <div className="bulk-progress">
      <div>
        <strong>{unavailable ? t('documents.bulkStatusUnavailable') : title}</strong>
        {!unavailable && description && <small>{description}</small>}
      </div>
      {unavailable ? (
        <Button
          size="sm"
          onClick={() => {
            fallbackFocus()?.focus()
            void query.refetch()
          }}
        >
          {t('common.tryAgain')}
        </Button>
      ) : (
        settled !== undefined && <Progress value={(settled / batch.total) * 100} label={title} />
      )}
      {(unavailable || level === 'warning' || level === 'error') && (
        <Button
          size="sm"
          variant="ghost"
          onClick={() => {
            fallbackFocus()?.focus()
            dismiss(id)
          }}
        >
          {t('documents.bulkRerunDismiss')}
        </Button>
      )}
    </div>
  )
}
