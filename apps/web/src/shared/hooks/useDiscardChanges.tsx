import { useState } from 'react'
import { useTranslation } from 'react-i18next'
import { ConfirmDialog } from '@/shared/ui'

export function useDiscardChanges(dirty: boolean, description: string, onClose: () => void) {
  const { t } = useTranslation()
  const [afterDiscard, setAfterDiscard] = useState<(() => void) | null>(null)
  const requestExit = (leave: () => void) => {
    if (dirty) setAfterDiscard(() => leave)
    else leave()
  }
  const cancel = () => setAfterDiscard(null)
  return {
    requestExit,
    // A second Escape can reach the editor before the new Radix layer registers.
    requestClose: afterDiscard ? cancel : () => requestExit(onClose),
    confirmation: afterDiscard && (
      <ConfirmDialog
        label={t('common.unsaved')}
        action={t('common.discard')}
        description={description}
        onClose={cancel}
        onConfirm={() => {
          cancel()
          afterDiscard()
        }}
      />
    ),
  }
}
