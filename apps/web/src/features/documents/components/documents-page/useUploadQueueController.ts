import { useCallback, useMemo, useRef, useState, type ChangeEvent, type DragEvent } from 'react'
import type { TFunction } from 'i18next'

import { documentsApi, getApiProblem } from '@/shared/api'
import { buildUploadFailureNotice } from '@/shared/lib/document-processing'
import type { DocumentItem, Library } from '@/shared/types'

import {
  buildUploadCandidates,
  normalizeUploadName,
  type UploadCandidate,
} from '@/features/documents/model/uploadCandidates'

import type { UploadQueueItem } from './documentsPageState'
import { useDocumentCommands } from './useDocumentCommands'

type UploadQueueControllerInput = {
  activeLibrary: Library | null
  activateListPollGrace: () => void
  errorMessage: (error: unknown, fallback: string) => string
  items: DocumentItem[]
  loadFirstPage: () => Promise<void>
  openExistingDocument: (documentId: string) => void
  t: TFunction
}

type PendingUploadSelection = {
  candidates: UploadCandidate[]
}

export function useUploadQueueController({
  activeLibrary,
  activateListPollGrace,
  errorMessage,
  items,
  loadFirstPage,
  openExistingDocument,
  t,
}: UploadQueueControllerInput) {
  const { pendingIds, submit } = useDocumentCommands({ activateListPollGrace, loadFirstPage, t })
  const [dragOver, setDragOver] = useState(false)
  const [uploadDialogHint, setUploadDialogHint] = useState('')
  const [pendingUploadSelection, setPendingUploadSelection] =
    useState<PendingUploadSelection | null>(null)
  const [uploadQueue, setUploadQueue] = useState<UploadQueueItem[]>([])
  const [duplicateConflict, setDuplicateConflict] = useState<{
    candidate: UploadCandidate
    documentHint: string
    existingDocId: string
    remaining: UploadCandidate[]
  } | null>(null)
  const fileInputRef = useRef<HTMLInputElement>(null)
  const folderInputRef = useRef<HTMLInputElement>(null)

  const doUploadFile = useCallback(
    async (candidate: UploadCandidate, documentHint: string): Promise<string | null> => {
      if (!activeLibrary) return null
      const id = crypto.randomUUID()
      setUploadQueue((prev) => [...prev, { id, name: candidate.name, state: 'uploading' }])
      try {
        const trimmedDocumentHint = documentHint.trim()
        await documentsApi.upload(activeLibrary.id, candidate.file, {
          documentHint: trimmedDocumentHint || undefined,
          externalKey: candidate.name,
          fileName: candidate.file.name,
          title: candidate.name,
        })
        activateListPollGrace()
        setUploadQueue((prev) =>
          prev.map((item) => (item.id === id ? { ...item, state: 'done' } : item)),
        )
        return null
      } catch (err) {
        const problem = getApiProblem(err)
        const existingDocumentId = problem?.body.existingDocumentId
        if (
          problem?.status === 409 &&
          problem.code === 'duplicate_content' &&
          typeof existingDocumentId === 'string'
        ) {
          setUploadQueue((prev) => prev.filter((item) => item.id !== id))
          return existingDocumentId
        }
        const notice = buildUploadFailureNotice(
          err,
          errorMessage(err, t('documents.uploadFailed')),
          t,
        )
        setUploadQueue((prev) =>
          prev.map((item) =>
            item.id === id
              ? {
                  ...item,
                  state: 'error',
                  error: notice.summary,
                  errorAction: notice.action,
                  errorDiagnosticCode: notice.diagnosticCode,
                  errorDiagnosticMessage: notice.diagnosticMessage,
                }
              : item,
          ),
        )
        return null
      }
    },
    [activeLibrary, activateListPollGrace, errorMessage, t],
  )

  const doReplaceFile = useCallback(
    async (docId: string, file: File, uploadName = file.name) => {
      const id = crypto.randomUUID()
      setUploadQueue((prev) => [...prev, { id, name: uploadName, state: 'uploading' }])
      try {
        await documentsApi.replace(docId, file, id)
        activateListPollGrace()
        setUploadQueue((prev) =>
          prev.map((item) => (item.id === id ? { ...item, state: 'done' } : item)),
        )
      } catch (err) {
        const notice = buildUploadFailureNotice(
          err,
          errorMessage(err, t('documents.replaceFileFailed')),
          t,
        )
        setUploadQueue((prev) =>
          prev.map((item) =>
            item.id === id
              ? {
                  ...item,
                  state: 'error',
                  error: notice.summary,
                  errorAction: notice.action,
                  errorDiagnosticCode: notice.diagnosticCode,
                  errorDiagnosticMessage: notice.diagnosticMessage,
                }
              : item,
          ),
        )
      }
    },
    [activateListPollGrace, errorMessage, t],
  )

  const finalizeUpload = useCallback(async () => {
    await loadFirstPage()
    // Failed rows stay in the queue with their own guidance; a batch toast
    // would repeat the same failure beside the persistent live region.
    setUploadQueue((prev) => prev.filter((item) => item.state === 'error'))
  }, [loadFirstPage])

  const processUploadQueue = useCallback(
    async (candidates: UploadCandidate[], documentHint: string) => {
      let remaining = candidates
      while (activeLibrary && remaining.length > 0) {
        const candidate = remaining[0]
        if (!candidate) break
        const rest = remaining.slice(1)
        const existing = items.find(
          (doc) =>
            doc.fileName !== null &&
            normalizeUploadName(doc.fileName).toLowerCase() === candidate.name.toLowerCase(),
        )
        if (existing) {
          setDuplicateConflict({
            candidate,
            documentHint,
            existingDocId: existing.id,
            remaining: rest,
          })
          return
        }
        const existingDocumentId = await doUploadFile(candidate, documentHint)
        if (existingDocumentId) {
          setDuplicateConflict({
            candidate,
            documentHint,
            existingDocId: existingDocumentId,
            remaining: rest,
          })
          return
        }
        remaining = rest
      }
      await finalizeUpload()
    },
    [activeLibrary, doUploadFile, finalizeUpload, items],
  )

  const uploadFiles = useCallback(
    (files: File[]) => {
      if (!activeLibrary) return
      const candidates = buildUploadCandidates(files)
      if (candidates.length === 0) return
      setPendingUploadSelection((current) => current ?? { candidates })
    },
    [activeLibrary],
  )
  const handleFileSelect = useCallback(
    (event: ChangeEvent<HTMLInputElement>) => {
      uploadFiles(Array.from(event.target.files ?? []))
      event.target.value = ''
    },
    [uploadFiles],
  )
  const handleDrop = useCallback(
    (event: DragEvent) => {
      event.preventDefault()
      setDragOver(false)
      uploadFiles(Array.from(event.dataTransfer.files))
    },
    [uploadFiles],
  )
  const cancelUploadDialog = useCallback(() => {
    setPendingUploadSelection(null)
    setUploadDialogHint('')
  }, [])
  const confirmUploadDialog = useCallback(async () => {
    if (!pendingUploadSelection) return
    const { candidates } = pendingUploadSelection
    const documentHint = uploadDialogHint.trim()
    setPendingUploadSelection(null)
    setUploadDialogHint('')
    await processUploadQueue(candidates, documentHint)
  }, [pendingUploadSelection, processUploadQueue, uploadDialogHint])
  const resolveDuplicate = useCallback(
    async (mode: 'replace' | 'open' | 'skip') => {
      if (!duplicateConflict) return
      const { candidate, documentHint, existingDocId, remaining } = duplicateConflict
      if (mode === 'replace') {
        const submitted = await submit([existingDocId], async () => {
          setDuplicateConflict(null)
          await doReplaceFile(existingDocId, candidate.file, candidate.name)
        })
        if (!submitted) return
      } else {
        setDuplicateConflict(null)
        if (mode === 'open') openExistingDocument(existingDocId)
      }
      await processUploadQueue(remaining, documentHint)
    },
    [doReplaceFile, duplicateConflict, openExistingDocument, processUploadQueue, submit],
  )

  return {
    cancelUploadDialog,
    confirmUploadDialog,
    dragOver,
    duplicateConflict,
    duplicatePending: !!duplicateConflict && pendingIds.has(duplicateConflict.existingDocId),
    fileInputRef,
    folderInputRef,
    handleFileSelect,
    handleFolderSelect: handleFileSelect,
    pendingUploads: useMemo(
      () => uploadQueue.filter((item) => item.state !== 'done'),
      [uploadQueue],
    ),
    resolveDuplicate,
    setUploadDialogHint,
    uploadDialogFileCount: pendingUploadSelection?.candidates.length ?? 0,
    uploadDialogHint,
    uploadDialogOpen: Boolean(pendingUploadSelection),
    dropTargetProps: {
      onDragLeave: () => setDragOver(false),
      onDragOver: (event: DragEvent) => {
        event.preventDefault()
        setDragOver(true)
      },
      onDrop: handleDrop,
    },
  }
}

export type UploadQueueController = ReturnType<typeof useUploadQueueController>
