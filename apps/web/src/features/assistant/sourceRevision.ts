import { toast } from 'sonner'
import { documentsApi } from '@/shared/api'
import { downloadBlob } from '@/shared/lib/downloadBlob'

export function hasSourceRevision(documentId: unknown, revisionId: unknown): boolean {
  return (
    typeof documentId === 'string' &&
    documentId.trim() !== '' &&
    typeof revisionId === 'string' &&
    revisionId.trim() !== ''
  )
}

export async function downloadSourceRevision(
  documentId: unknown,
  revisionId: unknown,
  failureMessage: string,
) {
  if (
    typeof documentId !== 'string' ||
    typeof revisionId !== 'string' ||
    !hasSourceRevision(documentId, revisionId)
  )
    return
  try {
    downloadBlob(await documentsApi.getSourceBlob(documentId, revisionId, { redirect: 'error' }))
  } catch {
    toast.error(failureMessage)
  }
}
