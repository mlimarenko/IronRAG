import { useState } from 'react'
import { useMutation, useQueryClient } from '@tanstack/react-query'
import type { TFunction } from 'i18next'
import { toast } from 'sonner'

import { adminApi, documentsApi, queries, type WebIngestRunListItem } from '@/shared/api'
import type { WebIngestPolicy } from '@/shared/api/generated'
import { getApiProblem } from '@/shared/api/runtime'
import type { Library } from '@/shared/types'
import { webRulesChanged, type WebIngestRequest } from '../../model/webIngestForm'

function webIngestFailureMessage(error: unknown, t: TFunction) {
  const status = getApiProblem(error)?.status
  if (status === 400) return t('documents.webIngestInvalid')
  if (status === 403) return t('documents.webIngestDenied')
  if (status === 409) return t('documents.webIngestConflict')
  if (status === 503) return t('documents.webIngestUnavailable')
  return t('documents.webIngestFailed')
}

type WebIngestControllerInput = {
  activeLibrary: Library
  errorMessage: (error: unknown, fallback: string) => string
  loadFirstPage: () => Promise<void>
  refreshWebRuns: () => Promise<void>
  t: TFunction
  webRuns: WebIngestRunListItem[]
}

type WebIngestDialogState = { libraryId: string; run?: WebIngestRunListItem }

export function useWebIngestController({
  activeLibrary,
  errorMessage,
  loadFirstPage,
  refreshWebRuns,
  t,
  webRuns,
}: WebIngestControllerInput) {
  const queryClient = useQueryClient()
  const [dialog, setDialog] = useState<WebIngestDialogState | null>(null)
  const libraryId = activeLibrary.id
  const addLinkOpen = dialog?.libraryId === libraryId
  const libraryOptions = queries.getCatalogLibraryOptions({ path: { libraryId } })

  const startRun = useMutation({
    scope: { id: `documents:web-ingest:${libraryId}` },
    mutationFn: async ({
      request,
      policy,
    }: {
      request: WebIngestRequest
      policy: WebIngestPolicy
    }) => {
      if (!addLinkOpen) return
      const { crawlFilter, materializationFilter } = request
      let rules = { crawlFilter, materializationFilter }
      const changed = webRulesChanged(policy, rules)
      if (changed) {
        try {
          const updated = await adminApi.updateWebIngestPolicy(libraryId, rules)
          queryClient.setQueryData(libraryOptions.queryKey, updated)
          rules = updated.webIngestPolicy
        } catch (error) {
          toast.error(t('documents.webIngestPolicySaveFailed'))
          throw error
        }
      }
      try {
        await documentsApi.createWebIngestRun({ ...request, libraryId, ...rules })
      } catch (error) {
        const message = webIngestFailureMessage(error, t)
        toast.error(changed ? t('documents.webRulesSaved', { message }) : message)
        throw error
      }
      setDialog((current) => (current === dialog ? null : current))
      toast.success(t('documents.webIngestStarted'))
      await Promise.all([refreshWebRuns(), loadFirstPage()])
    },
  })

  async function cancelRun(runId: string) {
    try {
      await documentsApi.cancelWebRun(runId)
      toast.success(t('documents.webIngestCancelRequested'))
      await refreshWebRuns()
    } catch (err) {
      toast.error(errorMessage(err, t('documents.webIngestCancelFailed')))
    }
  }

  return {
    addLinkOpen,
    cancelRun,
    closeDialog: () => setDialog(null),
    openCreateDialog: () => setDialog({ libraryId }),
    reuseRun: (run: WebIngestRunListItem) => setDialog({ libraryId: run.libraryId, run }),
    initialRun: dialog?.run,
    libraryOptions,
    refreshWebRuns,
    startWebIngest: startRun.mutate,
    webIngestLoading: startRun.isPending,
    webRuns,
  }
}

export type WebIngestController = ReturnType<typeof useWebIngestController>
