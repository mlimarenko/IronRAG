import { useMutation, useMutationState, useQueryClient, type Mutation } from '@tanstack/react-query'
import type { TFunction } from 'i18next'
import { useCallback, useMemo } from 'react'
import { toast } from 'sonner'

import { documentsApi, getApiProblem } from '@/shared/api'

import { reprocessFailureReason } from './documentsPageState'

const mutationKey = ['content', 'document-command'] as const
type Command = {
  ids: string[]
  run: () => Promise<unknown>
  refresh: (() => Promise<void>) | undefined
}

function documentIds(mutation: Mutation) {
  return (mutation.state.variables as Command).ids
}

export function commandUnconfirmed(error: unknown) {
  const problem = getApiProblem(error)
  return !problem?.status || (problem.status >= 500 && problem.code !== 'database_contention')
}

export function useDocumentCommands({
  activateListPollGrace,
  loadFirstPage,
  fetchSelectedDetail,
  t,
}: {
  activateListPollGrace: () => void
  loadFirstPage: () => Promise<void>
  fetchSelectedDetail?: (id: string) => Promise<void>
  t: TFunction
}) {
  const client = useQueryClient()
  const pending = useMutationState({
    filters: { mutationKey, exact: true, status: 'pending' },
    select: documentIds,
  })
  const pendingIds = useMemo(() => new Set(pending.flat()), [pending])
  const { mutateAsync } = useMutation({
    mutationKey,
    mutationFn: async ({ run, refresh }: Command) => {
      await run()
      // A failed read must not turn an accepted write into a retryable failure.
      if (refresh) {
        try {
          await refresh()
        } catch {
          toast.warning(t('documents.commandRefreshFailed'))
        }
      }
    },
  })
  // Both Escape and a second submit can precede the pending render.
  const isPending = useCallback(
    (targets: ReadonlySet<string>) => {
      const overlaps = (mutation: Mutation) => documentIds(mutation).some((id) => targets.has(id))
      return client.isMutating({ mutationKey, exact: true, predicate: overlaps }) > 0
    },
    [client],
  )
  const submit = useCallback(
    async (ids: string[], run: Command['run'], refresh?: Command['refresh']) => {
      if (!ids.length || isPending(new Set(ids))) return false
      await mutateAsync({ ids, run, refresh })
      return true
    },
    [isPending, mutateAsync],
  )

  const reprocessDocument = useCallback(
    async (id: string) => {
      if (!id) return
      try {
        await submit(
          [id],
          () => documentsApi.reprocess(id),
          async () => {
            activateListPollGrace()
            await Promise.all([loadFirstPage(), fetchSelectedDetail?.(id)])
          },
        )
      } catch (error) {
        if (commandUnconfirmed(error)) {
          toast.warning(t('documents.commandUnconfirmed'))
          return
        }
        toast.error(
          reprocessFailureReason(getApiProblem(error)?.code, t) ?? t('documents.reprocessFailed'),
        )
      }
    },
    [activateListPollGrace, fetchSelectedDetail, loadFirstPage, submit, t],
  )
  return { isPending, pendingIds, reprocessDocument, submit }
}
