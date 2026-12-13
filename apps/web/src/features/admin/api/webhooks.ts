import {
  skipToken,
  useMutation,
  useQuery,
  useQueryClient,
  type QueryClient,
} from '@tanstack/react-query'
import { useEffect } from 'react'
import { queries, ResponseContractError, unwrap } from '@/shared/api'
import { isHttpUrl } from '@/shared/lib/httpUrl'
import { Webhooks } from '@/shared/api/generated'
import type {
  CreateSubscriptionRequest,
  SubscriptionListPageResponse,
  SubscriptionResponse,
  UpdateSubscriptionRequest,
} from '@/shared/api/generated'
import {
  WEBHOOK_EVENT_TYPES,
  type WebhookDeletion,
  type WebhookEventType,
} from '../model/webhookModel'

const DELETE_RETRY_DELAY_MS = 1_000

type CreateWebhookVariables = Readonly<{
  body: CreateSubscriptionRequest
}>

type UpdateWebhookVariables = Readonly<{
  body: UpdateSubscriptionRequest
  subscriptionId: string
}>

type DeleteWebhookVariables = Readonly<{
  onDraining: () => void
  subscriptionId: string
}>

type Deletions = Record<string, WebhookDeletion>

function validateSubscription(item: SubscriptionResponse, workspaceId: string) {
  if (
    typeof item?.id !== 'string' ||
    !item.id ||
    item.workspaceId !== workspaceId ||
    typeof item.displayName !== 'string' ||
    !item.displayName ||
    !Number.isFinite(Date.parse(item.createdAt)) ||
    typeof item.active !== 'boolean' ||
    typeof item.deletionPending !== 'boolean' ||
    (item.deletionPending && item.active) ||
    !isHttpUrl(item.targetUrl) ||
    !Array.isArray(item.eventTypes) ||
    item.eventTypes.some((event) => typeof event !== 'string')
  ) {
    throw new ResponseContractError('Inconsistent webhook subscription')
  }
}

function replaceSubscription(client: QueryClient, item: SubscriptionResponse) {
  client.setQueryData<SubscriptionListPageResponse>(
    queries.listWebhookSubscriptionsQueryKey({ path: { workspaceId: item.workspaceId } }),
    (page) =>
      page && { ...page, items: page.items.map((row) => (row.id === item.id ? item : row)) },
  )
}

export function useWebhookDetail(workspaceId: string, subscriptionId: string | null) {
  const client = useQueryClient()
  const detail = useQuery({
    ...queries.getWebhookSubscriptionOptions({ path: { subscriptionId: subscriptionId ?? '' } }),
    enabled: subscriptionId !== null,
    refetchOnMount: 'always',
    select: (item) => {
      validateSubscription(item, workspaceId)
      const eventTypes = item.eventTypes.filter((event): event is WebhookEventType =>
        WEBHOOK_EVENT_TYPES.includes(event as WebhookEventType),
      )
      if (item.id !== subscriptionId || eventTypes.length !== item.eventTypes.length) {
        throw new ResponseContractError('Cannot edit this webhook subscription')
      }
      return { ...item, eventTypes }
    },
  })
  const pending =
    detail.isSuccess && detail.isFetchedAfterMount && detail.data.deletionPending
      ? detail.data
      : null
  useEffect(() => {
    if (pending) replaceSubscription(client, pending)
  }, [client, pending])
  return detail
}

// The API has a cursor but no subscription search or sort. Publish a complete
// workspace list to the local grid, never a partial set of filter values.
export function useWebhookSubscriptions(workspaceId: string) {
  const path = { workspaceId }
  return useQuery({
    queryKey: queries.listWebhookSubscriptionsQueryKey({ path }),
    enabled: Boolean(workspaceId),
    queryFn: async ({ signal }): Promise<SubscriptionListPageResponse> => {
      const items: SubscriptionResponse[] = []
      const ids = new Set<string>()
      const cursors = new Set<string>()
      let cursor: string | undefined
      do {
        const { data } = await Webhooks.listWebhookSubscriptions({
          path,
          query: { limit: 200, ...(cursor && { cursor }) },
          signal,
          throwOnError: true,
        })
        if (!Array.isArray(data?.items)) throw new ResponseContractError('Missing webhook list')
        for (const item of data.items) {
          validateSubscription(item, path.workspaceId)
          if (ids.has(item.id)) throw new ResponseContractError('Duplicate webhook subscription')
          ids.add(item.id)
          items.push(item)
        }
        cursor = data.nextCursor ?? undefined
        if (cursor !== undefined) {
          if (typeof cursor !== 'string' || !cursor || !data.items.length || cursors.has(cursor)) {
            throw new ResponseContractError('Webhook cursor did not advance')
          }
          cursors.add(cursor)
        }
      } while (cursor)
      return { items }
    },
  })
}

export function useWebhookMutations(workspaceId: string) {
  const queryClient = useQueryClient()
  const listKey = queries.listWebhookSubscriptionsQueryKey({ path: { workspaceId } })

  const createWebhook = useMutation({
    mutationKey: ['admin', 'webhooks', 'create'],
    mutationFn: async ({ body }: CreateWebhookVariables) => {
      const result = await Webhooks.createWebhookSubscription({
        path: { workspaceId },
        body,
      })
      const created = unwrap<SubscriptionResponse>(result)
      validateSubscription(created, workspaceId)
      return created
    },
    onSuccess: () => {
      void queryClient.invalidateQueries({ queryKey: listKey })
    },
  })

  const updateWebhook = useMutation({
    mutationKey: ['admin', 'webhooks', 'update'],
    mutationFn: async ({ body, subscriptionId }: UpdateWebhookVariables) => {
      const result = await Webhooks.updateWebhookSubscription({ path: { subscriptionId }, body })
      const updated = unwrap<SubscriptionResponse>(result)
      validateSubscription(updated, workspaceId)
      if (updated.id !== subscriptionId)
        throw new ResponseContractError('Unexpected updated webhook')
      return updated
    },
    onSuccess: (subscription) => {
      replaceSubscription(queryClient, subscription)
      void queryClient.invalidateQueries({ queryKey: listKey })
    },
  })

  return { createWebhook, updateWebhook }
}

export function useWebhookDeletion(workspaceId: string) {
  const queryClient = useQueryClient()
  const listKey = queries.listWebhookSubscriptionsQueryKey({ path: { workspaceId } })
  // Only this client knows whether it is still polling or the last DELETE failed.
  const key = ['admin', 'webhooks', 'delete', workspaceId]
  const { data: deletions = {} } = useQuery<Deletions>({
    queryKey: key,
    queryFn: skipToken,
    initialData: {},
    gcTime: Infinity,
  })
  const currentReceipt = () => queryClient.getQueryCache().find({ queryKey: key })
  const deleteWebhook = useMutation({
    mutationKey: key,
    onMutate: currentReceipt,
    mutationFn: async ({ subscriptionId, onDraining }: DeleteWebhookVariables) => {
      const receipt = currentReceipt()
      let draining = false
      while (receipt && receipt === currentReceipt()) {
        const result = await Webhooks.deleteWebhookSubscription({ path: { subscriptionId } })
        if (receipt !== currentReceipt()) break
        unwrap(result)
        if (result.response?.status === 204) return
        if (result.response?.status !== 202)
          throw new ResponseContractError('Unexpected webhook delete status')
        if (!draining) {
          queryClient.setQueryData<Deletions>(
            key,
            (current) => current && { ...current, [subscriptionId]: 'draining' },
          )
          onDraining()
          draining = true
        }
        await new Promise((resolve) => window.setTimeout(resolve, DELETE_RETRY_DELAY_MS))
      }
      throw new Error('Webhook deletion session ended')
    },
    onError: (_error, { subscriptionId }, receipt) => {
      if (receipt !== currentReceipt()) return
      queryClient.setQueryData<Deletions>(key, (current) =>
        current?.[subscriptionId] ? { ...current, [subscriptionId]: 'interrupted' } : undefined,
      )
    },
    onSuccess: (_result, variables, receipt) => {
      if (receipt !== currentReceipt()) return
      queryClient.setQueriesData<SubscriptionListPageResponse>(
        { queryKey: listKey },
        (page) =>
          page && {
            ...page,
            items: page.items.filter((item) => item.id !== variables.subscriptionId),
          },
      )
      queryClient.setQueryData<Deletions>(key, (current) => {
        if (!current?.[variables.subscriptionId]) return
        const remaining = { ...current }
        delete remaining[variables.subscriptionId]
        return remaining
      })
      queryClient.removeQueries({
        queryKey: queries.getWebhookSubscriptionQueryKey({
          path: { subscriptionId: variables.subscriptionId },
        }),
      })
      queryClient.removeQueries({
        queryKey: queries.listWebhookDeliveryAttemptsQueryKey({
          path: { subscriptionId: variables.subscriptionId },
        }),
      })
    },
    onSettled: (_result, _error, _variables, receipt) => {
      if (receipt === currentReceipt()) void queryClient.invalidateQueries({ queryKey: listKey })
    },
  })

  return { deleteWebhook, deletions }
}
