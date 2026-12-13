import { useCallback } from 'react'
import { useQuery, useQueryClient } from '@tanstack/react-query'

import { queries } from '@/shared/api'
import type { DocumentItem } from '@/shared/types'
import { editableRevision, editableSource } from '../editor/editorSurfaceMode'

import { SELECTED_DETAIL_REFRESH_MS } from './documentsPageState'

export function useInspectorQueries(selectedDoc: DocumentItem | null) {
  const queryClient = useQueryClient()
  const isSelectedTerminal =
    selectedDoc?.status === 'ready' ||
    selectedDoc?.status === 'failed' ||
    selectedDoc?.status === 'canceled'
  const docQuery = useQuery({
    ...queries.getContentDocumentOptions({
      path: { documentId: selectedDoc?.id ?? '' },
    }),
    enabled: !!selectedDoc?.id,
    staleTime: 0,
    refetchInterval: isSelectedTerminal ? false : SELECTED_DETAIL_REFRESH_MS,
    refetchIntervalInBackground: false,
  })
  const fetchSelectedDetail = useCallback(
    async (documentId: string) => {
      await queryClient.invalidateQueries({
        queryKey: queries.getContentDocumentOptions({ path: { documentId } }).queryKey,
      })
    },
    [queryClient],
  )
  const result = docQuery.isSuccess ? docQuery.data : null
  const detail =
    selectedDoc &&
    result?.document?.id === selectedDoc.id &&
    (!result.activeRevision || result.activeRevision.document_id === selectedDoc.id)
      ? result
      : null
  const revision = detail?.activeRevision
  const hintRevision = editableRevision(detail)
  return {
    fetchSelectedDetail,
    inspectorLifecycle: detail?.lifecycle ?? null,
    inspectorDetailPending: docQuery.isPending,
    document: selectedDoc
      ? {
          ...selectedDoc,
          fileName: detail?.fileName ?? null,
          fileType: revision?.mime_type ?? null,
          fileSize: revision?.byte_size ?? null,
          documentHint: revision?.document_hint ?? undefined,
          hintBase: hintRevision
            ? { revisionId: hintRevision.id, documentHint: hintRevision.document_hint ?? null }
            : null,
          editorSource: editableSource(detail),
        }
      : null,
  }
}
