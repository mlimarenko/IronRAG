import { useQuery, useQueryClient } from '@tanstack/react-query'
import { useCallback, useEffect, useRef, useState } from 'react'
import type { TFunction } from 'i18next'
import { toast } from 'sonner'

import { type DocumentHintBase, documentsApi, queries } from '@/shared/api'
import { downloadBlob } from '@/shared/lib/downloadBlob'
import type { DocumentItem } from '@/shared/types'

import { documentEditConflict } from './documentsPageState'
import { commandUnconfirmed, useDocumentCommands } from './useDocumentCommands'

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

function commandFailure(error: unknown, fallback: string) {
  if (documentEditConflict(error) === 'busy') return 'documents.mutationConflict'
  return commandUnconfirmed(error) ? 'documents.commandUnconfirmed' : fallback
}

export function revisionFileName(fileName: string, revisionNumber: number): string {
  const lastDot = fileName.lastIndexOf('.')
  const suffix = ` (v${revisionNumber})`
  if (lastDot <= 0) return `${fileName}${suffix}`
  return `${fileName.slice(0, lastDot)}${suffix}${fileName.slice(lastDot)}`
}

export function useDocumentInspectorController(input: Input) {
  const queryClient = useQueryClient()
  const id = input.document?.id ?? ''
  const currentIdRef = useRef(id)
  currentIdRef.current = id
  const mountedRef = useRef(true)
  useEffect(() => {
    mountedRef.current = true
    return () => {
      mountedRef.current = false
    }
  }, [])
  const isCurrent = useCallback(() => mountedRef.current && currentIdRef.current === id, [id])
  const { isPending, pendingIds, reprocessDocument, submit } = useDocumentCommands(input)
  const [segmentOffset, setSegmentOffset] = useState(0)
  const [factOffset, setFactOffset] = useState(0)
  const downloads = useRef(new Set<string>())
  const [errorKeys, setOperationErrors] = useState<Record<string, string>>({})
  const [trackedDocumentId, setTrackedDocumentId] = useState(id)
  if (trackedDocumentId !== id) {
    setTrackedDocumentId(id)
    setSegmentOffset(0)
    setFactOffset(0)
    downloads.current.clear()
    setOperationErrors({})
  }
  const operationErrors = Object.fromEntries(
    Object.entries(errorKeys).map(([action, key]) => [action, key ? input.t(key) : '']),
  )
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
        if (!isCurrent()) return null
        const { queryKey } = queries.getContentDocumentOptions({ path: { documentId: id } })
        await queryClient.cancelQueries({ queryKey, exact: true })
        if (!isCurrent()) return null
        queryClient.setQueryData(queryKey, saved)
        toast.success(input.t('documents.documentHintUpdated'))
        return null
      } catch (error) {
        if (!isCurrent()) return null
        const conflict = documentEditConflict(error)
        if (!conflict) return input.t('documents.documentHintUpdateFailed')
        await input.fetchSelectedDetail(id).catch(() => {})
        return conflict === 'busy'
          ? input.t('documents.mutationConflict')
          : input.t('documents.hintConflict')
      }
    },
    [id, input, isCurrent, queryClient],
  )

  const replace = useCallback(
    async (file: File, key: string) => {
      if (!id) return false
      try {
        return await submit(
          [id],
          async () => {
            await documentsApi.replace(id, file, key)
            if (isCurrent()) {
              setOperationErrors((errors) => ({ ...errors, replace: '' }))
              toast.success(input.t('documents.replaceFileSuccess'))
            }
          },
          refreshAfterReplacement,
        )
      } catch (error) {
        if (isCurrent()) {
          setOperationErrors((errors) => ({
            ...errors,
            replace: commandFailure(error, 'documents.replaceFileFailed'),
          }))
        }
        return false
      }
    },
    [id, input, isCurrent, refreshAfterReplacement, submit],
  )

  const remove = useCallback(
    async (key: string) => {
      if (!id) return
      try {
        await submit(
          [id],
          async () => {
            await documentsApi.delete(id, key)
            if (!isCurrent()) return
            setOperationErrors((errors) => ({ ...errors, remove: '' }))
            input.onClose()
          },
          input.loadFirstPage,
        )
      } catch (error) {
        if (isCurrent()) {
          setOperationErrors((errors) => ({
            ...errors,
            remove: commandFailure(error, 'documents.deleteFailed'),
          }))
        }
      }
    },
    [id, input, isCurrent, submit],
  )

  const download = useCallback(
    async (revision?: { id: string; revisionNumber: number }) => {
      if (!id || !input.document) return
      const action = `download:${revision?.id ?? ''}`
      const downloadKey = `download:${id}:${revision?.id ?? ''}`
      if (downloads.current.has(downloadKey)) return
      downloads.current.add(downloadKey)
      try {
        const blob = await documentsApi.getSourceBlob(id, revision?.id)
        if (!isCurrent()) return
        // An absent publication name must not be reconstructed from identity.
        const fileName = input.document.fileName
        downloadBlob(
          blob,
          fileName !== null && revision
            ? revisionFileName(fileName, revision.revisionNumber)
            : (fileName ?? ''),
        )
        setOperationErrors((errors) => ({ ...errors, [action]: '' }))
      } catch {
        if (isCurrent()) {
          setOperationErrors((errors) => ({ ...errors, [action]: 'documents.downloadFailed' }))
        }
      } finally {
        downloads.current.delete(downloadKey)
      }
    },
    [id, input, isCurrent],
  )

  return {
    commandPending: pendingIds.has(id),
    isCommandPending: () => isPending(new Set([id])),
    download,
    errorMessage: input.errorMessage,
    operationErrors,
    factOffset,
    facts,
    PAGE_LIMIT,
    refreshAfterReplacement,
    refreshDocument,
    remove,
    replace,
    retry: () => reprocessDocument(id),
    revisions,
    saveHint,
    segmentOffset,
    segments,
    setFactOffset,
    setSegmentOffset,
  }
}

export type DocumentInspectorController = ReturnType<typeof useDocumentInspectorController>
