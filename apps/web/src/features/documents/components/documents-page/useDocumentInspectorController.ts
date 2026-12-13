import { useQuery, useQueryClient } from '@tanstack/react-query'
import { useCallback, useState } from 'react'
import type { TFunction } from 'i18next'
import { toast } from 'sonner'

import { type DocumentHintBase, documentsApi, getApiProblem, queries } from '@/shared/api'
import { downloadBlob } from '@/shared/lib/downloadBlob'
import type { DocumentItem } from '@/shared/types'

import { documentEditConflict, reprocessFailureReason } from './documentsPageState'

type Section = 'pipeline' | 'revisions' | 'segments' | 'facts'

type Input = {
  activateListPollGrace: () => void
  document: DocumentItem | null
  errorMessage: (error: unknown, fallback: string) => string
  fetchSelectedDetail: (documentId: string) => Promise<void>
  loadFirstPage: () => Promise<void>
  onClose: () => void
  section: Section
  t: TFunction
}

const PAGE_LIMIT = 50

export function revisionFileName(fileName: string, revisionNumber: number): string {
  const lastDot = fileName.lastIndexOf('.')
  const suffix = ` (v${revisionNumber})`
  if (lastDot <= 0) return `${fileName}${suffix}`
  return `${fileName.slice(0, lastDot)}${suffix}${fileName.slice(lastDot)}`
}

export function useDocumentInspectorController(input: Input) {
  const queryClient = useQueryClient()
  const id = input.document?.id ?? ''
  const [segmentOffset, setSegmentOffset] = useState(0)
  const [factOffset, setFactOffset] = useState(0)
  const revisions = useQuery({
    ...queries.listContentRevisionsOptions({ path: { documentId: id } }),
    enabled: !!id && input.section === 'revisions',
  })
  const segments = useQuery({
    ...queries.listContentPreparedSegmentsOptions({
      path: { documentId: id },
      query: { offset: segmentOffset, limit: PAGE_LIMIT },
    }),
    enabled: !!id && input.section === 'segments',
  })
  const facts = useQuery({
    ...queries.listContentTechnicalFactsOptions({
      path: { documentId: id },
      query: { offset: factOffset, limit: PAGE_LIMIT },
    }),
    enabled: !!id && input.section === 'facts',
  })

  const refreshDocument = useCallback(async () => {
    if (!id) return
    await Promise.all([input.loadFirstPage(), input.fetchSelectedDetail(id)])
  }, [id, input])

  const refreshAfterReplacement = useCallback(async () => {
    input.activateListPollGrace()
    await Promise.all([
      queryClient.invalidateQueries({
        queryKey: queries.listContentRevisionsOptions({ path: { documentId: id } }).queryKey,
      }),
      refreshDocument(),
    ])
  }, [id, input, queryClient, refreshDocument])

  const saveHint = useCallback(
    async (hint: string, base: DocumentHintBase) => {
      if (!id) return input.t('documents.documentHintUpdateFailed')
      try {
        const saved = await documentsApi.updateDocumentHint(id, hint.trim() || null, base)
        const { queryKey } = queries.getContentDocumentOptions({ path: { documentId: id } })
        await queryClient.cancelQueries({ queryKey, exact: true })
        queryClient.setQueryData(queryKey, saved)
        toast.success(input.t('documents.documentHintUpdated'))
        return null
      } catch (error) {
        const conflict = documentEditConflict(error)
        if (!conflict) return input.t('documents.documentHintUpdateFailed')
        await input.fetchSelectedDetail(id).catch(() => {})
        return conflict === 'busy'
          ? input.t('documents.mutationConflict')
          : input.t('documents.hintConflict')
      }
    },
    [id, input, queryClient],
  )

  const retry = useCallback(async () => {
    if (!id) return
    try {
      await documentsApi.reprocess(id)
      input.activateListPollGrace()
      await refreshDocument()
    } catch (error) {
      toast.error(
        reprocessFailureReason(getApiProblem(error)?.code, input.t) ??
          input.t('documents.reprocessFailed'),
      )
    }
  }, [id, input, refreshDocument])

  const replace = useCallback(
    async (file: File) => {
      if (!id) return false
      try {
        await documentsApi.replace(id, file)
        await refreshAfterReplacement()
        toast.success(input.t('documents.replaceFileSuccess'))
        return true
      } catch (error) {
        toast.error(input.errorMessage(error, input.t('documents.replaceFileFailed')))
        return false
      }
    },
    [id, input, refreshAfterReplacement],
  )

  const remove = useCallback(async () => {
    if (!id) return
    try {
      await documentsApi.delete(id)
      input.onClose()
      await input.loadFirstPage()
    } catch (error) {
      toast.error(input.errorMessage(error, input.t('documents.deleteFailed')))
    }
  }, [id, input])

  const download = useCallback(
    async (revision?: { id: string; revisionNumber: number }) => {
      if (!id || !input.document) return
      try {
        const blob = await documentsApi.getSourceBlob(id, revision?.id)
        // An absent publication name must not be reconstructed from identity.
        const fileName = input.document.fileName
        downloadBlob(
          blob,
          fileName !== null && revision
            ? revisionFileName(fileName, revision.revisionNumber)
            : (fileName ?? ''),
        )
      } catch {
        const fallback = revision
          ? input.t('documents.revisionDownloadFailed')
          : input.t('documents.failedToLoad')
        toast.error(fallback)
      }
    },
    [id, input],
  )

  return {
    download,
    errorMessage: input.errorMessage,
    factOffset,
    facts,
    PAGE_LIMIT,
    refreshAfterReplacement,
    refreshDocument,
    remove,
    replace,
    retry,
    revisions,
    saveHint,
    segmentOffset,
    segments,
    setFactOffset,
    setSegmentOffset,
  }
}

export type DocumentInspectorController = ReturnType<typeof useDocumentInspectorController>
