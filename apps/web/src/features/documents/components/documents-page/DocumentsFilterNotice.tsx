import { AlertTriangle, Inbox, Info } from 'lucide-react'
import { useTranslation } from 'react-i18next'

import { Button, NoticeState } from '@/shared/ui'

import type { IndexingFilterBucket } from './documentsPageState'

type Props = {
  bucket: IndexingFilterBucket
  hasRows: boolean
  emptyText: string | null
  reprocessableCount: number
  canWrite: boolean
  onClear: () => void
  onSelectReprocessable: () => void
}

const NOTICE_KEYS: Record<IndexingFilterBucket, { title: string; detail: string; gap: boolean }> = {
  vectorgap: {
    title: 'documents.filterNotice.vectorGapTitle',
    detail: 'documents.filterNotice.vectorGapDetail',
    gap: true,
  },
  graphgap: {
    title: 'documents.filterNotice.graphGapTitle',
    detail: 'documents.filterNotice.graphGapDetail',
    gap: true,
  },
  graphready: {
    title: 'documents.filterNotice.graphReadyTitle',
    detail: 'documents.filterNotice.graphReadyDetail',
    gap: false,
  },
}

export function DocumentsFilterNotice({
  bucket,
  hasRows,
  emptyText,
  reprocessableCount,
  canWrite,
  onClear,
  onSelectReprocessable,
}: Readonly<Props>) {
  const { t } = useTranslation()
  const notice = NOTICE_KEYS[bucket]
  const clear = (
    <Button
      size="sm"
      variant={emptyText ? 'outline' : 'ghost'}
      onClick={(event) => {
        event.currentTarget.closest<HTMLElement>('[role="tabpanel"]')?.focus()
        onClear()
      }}
    >
      {t('documents.filterNotice.clear')}
    </Button>
  )
  if (emptyText) {
    return (
      <div role="status">
        <NoticeState
          title={emptyText}
          icon={<Inbox size={26} aria-hidden="true" />}
          action={clear}
        />
      </div>
    )
  }
  const gap = hasRows && notice.gap
  return (
    <div className="documents-filter-notice" role="note" data-gap={gap}>
      {gap ? <AlertTriangle size={18} aria-hidden="true" /> : <Info size={18} aria-hidden="true" />}
      <div className="documents-filter-notice__body">
        <strong>{t(notice.title)}</strong>
        {hasRows && <p>{t(notice.detail)}</p>}
        {gap && canWrite && reprocessableCount === 0 && (
          <small>{t('documents.filterNotice.nothingReprocessable')}</small>
        )}
      </div>
      <div className="documents-filter-notice__action">
        {gap && canWrite && reprocessableCount > 0 && (
          <Button size="sm" onClick={onSelectReprocessable}>
            {t('documents.filterNotice.selectReprocessable', { count: reprocessableCount })}
          </Button>
        )}
        {clear}
      </div>
    </div>
  )
}
