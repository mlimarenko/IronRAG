import { FilePlus2, Link2, RefreshCw } from 'lucide-react'
import type { Ref } from 'react'
import { useTranslation } from 'react-i18next'

import { Button } from '@/shared/ui'

import type { DocumentsPageTab } from './documentsPageState'

export function DocumentsPageActions({
  canAdd,
  ingestionReady,
  onAdd,
  onRefresh,
  refreshButton,
  refreshing,
  tab,
}: Readonly<{
  canAdd: boolean
  ingestionReady: boolean
  onAdd: () => void
  onRefresh: () => void
  refreshButton: Ref<HTMLButtonElement>
  refreshing: boolean
  tab: DocumentsPageTab
}>) {
  const { t } = useTranslation()
  const AddIcon = tab === 'documents' ? FilePlus2 : Link2
  return (
    <>
      <Button
        ref={refreshButton}
        onClick={refreshing ? undefined : onRefresh}
        aria-disabled={refreshing}
      >
        <RefreshCw className={refreshing ? 'spin' : ''} size={15} />
        {t('common.refresh')}
      </Button>
      {canAdd && (
        <Button variant="default" disabled={!ingestionReady} onClick={onAdd}>
          <AddIcon size={15} />
          {tab === 'documents' ? t('documents.uploadDocuments') : t('documents.addLink')}
        </Button>
      )}
    </>
  )
}
