import type { TFunction } from 'i18next'

import { ASYNC_OPERATION_TERMINAL_STATES, type AsyncOperationDetail } from '@/shared/api'
import type {
  BatchCancelResponse,
  BatchDocumentOperationAcceptedResponse,
} from '@/shared/api/generated'
import { reprocessFailureReason } from './documentsPageState'

type Cancellation = {
  kind: 'cancel'
  jobs: number
  total: number
  completed: number
  failed: number
}
type AcceptedBatch = Omit<BatchDocumentOperationAcceptedResponse, 'batchOperationId'> & {
  kind: 'delete' | 'reprocess'
}
export type DocumentBatch = { id: string } & (AcceptedBatch | Cancellation)

function isCount(value: number) {
  return Number.isSafeInteger(value) && value >= 0
}

function indexUniqueCancellationRows(
  ids: ReadonlySet<string>,
  results: BatchCancelResponse['results'],
) {
  const rows = new Map<string, BatchCancelResponse['results'][number] | null>()
  for (const row of results) {
    if (ids.has(row?.documentId)) {
      rows.set(row.documentId, rows.has(row.documentId) ? null : row)
    }
  }
  return rows
}

function summarizeCancellationRows(
  ids: ReadonlySet<string>,
  rows: ReadonlyMap<string, BatchCancelResponse['results'][number] | null>,
) {
  const remaining = new Set(ids)
  let jobs = 0
  let failed = 0
  for (const [id, row] of rows) {
    if (row?.success === false) failed++
    if (row?.success === true && !row.error && isCount(row.jobsCancelled)) {
      remaining.delete(id)
      jobs += row.jobsCancelled
    }
  }
  return { remaining, jobs, failed }
}

export function cancellationResult(ids: ReadonlySet<string>, response: BatchCancelResponse) {
  // The server returns rows in completion order. Only a unique, confirmed
  // success can remove an ID from the submitted selection.
  const results = Array.isArray(response?.results) ? response.results : []
  const rows = indexUniqueCancellationRows(ids, results)
  const { remaining, jobs, failed } = summarizeCancellationRows(ids, rows)
  const total = ids.size
  const completed = total - remaining.size
  const consistent =
    results.length <= total &&
    isCount(response?.cancelledCount) &&
    isCount(response.failedCount) &&
    response.cancelledCount >= completed &&
    response.failedCount >= failed &&
    response.cancelledCount + response.failedCount <= total &&
    Number.isSafeInteger(jobs)
  const result: Cancellation = consistent
    ? { kind: 'cancel', total, completed, failed, jobs }
    : { kind: 'cancel', total, completed: 0, failed: 0, jobs: 0 }
  return { result, remaining: consistent ? remaining : new Set(ids) }
}

export function batchPhase(batch: DocumentBatch, operation: AsyncOperationDetail | undefined) {
  if (batch.kind === 'cancel') return 'finished'
  if (operation === undefined) return 'pending'
  const progress = operation?.progress
  if (
    !progress ||
    operation.id !== batch.id ||
    operation.operationKind !== `batch_${batch.kind}_documents` ||
    operation.libraryId !== batch.libraryId ||
    operation.workspaceId !== batch.workspaceId ||
    ![progress.completed, progress.failed, progress.total, progress.inFlight].every(isCount) ||
    progress.completed + progress.failed + progress.inFlight !== progress.total ||
    progress.total > batch.total
  ) {
    return 'unconfirmed'
  }
  if (operation.status === 'accepted' || operation.status === 'processing') return 'pending'
  if (
    !ASYNC_OPERATION_TERMINAL_STATES.has(operation.status) ||
    (operation.status === 'ready') !== (progress.completed === batch.total)
  ) {
    return 'unconfirmed'
  }
  return 'finished'
}

type Message = {
  level: 'pending' | 'success' | 'warning' | 'error'
  title: string
  description?: string | undefined
  settled?: number
}

const SUMMARY_TITLE_KEY: Readonly<Record<DocumentBatch['kind'], string>> = {
  cancel: 'documents.bulkCancelSummary',
  delete: 'documents.bulkDeleteSummary',
  reprocess: 'documents.bulkReprocessSummary',
}

const FAILED_TITLE_KEY: Readonly<Record<DocumentBatch['kind'], string>> = {
  cancel: 'documents.bulkCancelFailed',
  delete: 'documents.bulkDeleteFailed',
  reprocess: 'documents.bulkReprocessFailed',
}

function settledBatchDescription(
  batch: DocumentBatch,
  operation: AsyncOperationDetail | undefined,
  counts: { completed: number; failed: number; settled: number },
  t: TFunction,
): string | undefined {
  const { kind, total } = batch
  const { completed, failed, settled } = counts
  const status = operation?.status
  const reason = kind === 'reprocess' ? reprocessFailureReason(operation?.failureCode, t) : null
  const parts = [
    kind === 'cancel' && completed > 0 && t('documents.bulkJobsCanceled', { count: batch.jobs }),
    failed > 0 && t('documents.bulkFailedCount', { count: failed }),
    settled < total && t('documents.bulkUnconfirmedCount', { count: total - settled }),
    status === 'canceled' && t('documents.bulkCanceled'),
    status === 'superseded' && t('documents.bulkSuperseded'),
    reason || (settled < total && t('documents.bulkCheckStatus')),
  ].filter(Boolean)
  return parts.length ? parts.join(' ') : undefined
}

function batchMessageLevel(completed: number, failed: number, total: number): Message['level'] {
  if (completed === total) return 'success'
  if (failed === total) return 'error'
  return 'warning'
}

export function batchMessage(
  batch: DocumentBatch,
  operation: AsyncOperationDetail | undefined,
  t: TFunction,
): Message {
  const { kind, total } = batch
  const phase = batchPhase(batch, operation)
  if (phase === 'unconfirmed') {
    return { level: 'warning', title: t('documents.commandUnconfirmed') }
  }
  const counts = kind === 'cancel' ? batch : operation?.progress
  const completed = counts?.completed ?? 0
  const failed = counts?.failed ?? 0
  const settled = completed + failed
  if (phase === 'pending') {
    const pendingKey =
      kind === 'delete' ? 'documents.bulkDeleteInFlight' : 'documents.bulkRerunInFlight'
    return {
      level: 'pending',
      settled,
      title: t(pendingKey, { settled, total }),
      description: failed ? t('documents.bulkFailedCount', { count: failed }) : undefined,
    }
  }
  const title =
    failed === total ? t(FAILED_TITLE_KEY[kind]) : t(SUMMARY_TITLE_KEY[kind], { completed, total })
  return {
    level: batchMessageLevel(completed, failed, total),
    title,
    description: settledBatchDescription(batch, operation, { completed, failed, settled }, t),
  }
}
