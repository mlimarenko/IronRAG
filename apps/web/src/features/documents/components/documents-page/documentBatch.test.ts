import { describe, expect, it } from 'vitest'

import type { AsyncOperationDetail } from '@/shared/api'
import i18n from '@/shared/i18n'
import { batchMessage, cancellationResult } from './documentBatch'

const t = i18n.getFixedT('en')
const ids = new Set(['a', 'b'])
const success = { documentId: 'a', success: true, jobsCancelled: 2 }
const failure = { documentId: 'b', success: false, jobsCancelled: 0, error: 'private' }

describe('cancellation receipts', () => {
  it.each([
    { results: [], cancelledCount: 0, failedCount: 0 },
    { results: [success, success], cancelledCount: 2, failedCount: 0 },
    { results: [success, failure], cancelledCount: 0, failedCount: 2 },
    { results: [{ ...success, documentId: 'other' }, failure], cancelledCount: 1, failedCount: 1 },
    {
      results: [success, { ...success, documentId: 'b' }, { ...failure, documentId: 'other' }],
      cancelledCount: 2,
      failedCount: 0,
    },
  ])('does not clear missing, repeated or contradictory confirmations', (response) => {
    const { result, remaining } = cancellationResult(ids, response)
    expect(remaining).toEqual(ids)
    const message = batchMessage({ ...result, id: 'notice' }, undefined, t)
    expect(message.level).toBe('warning')
    expect(message.description).toContain('Unconfirmed:')
    expect(message.description).not.toContain('private')
    expect(message.description).not.toContain('Jobs cancelled:')
  })

  it('distinguishes refused documents from cancelled jobs', () => {
    const { result, remaining } = cancellationResult(ids, {
      cancelledCount: 0,
      failedCount: 2,
      results: [failure, { ...failure, documentId: 'a' }],
    })
    expect(remaining).toEqual(ids)
    expect(batchMessage({ ...result, id: 'notice' }, undefined, t)).toMatchObject({
      level: 'error',
      description: 'Failed: 2.',
    })
  })
})

describe.each(['delete', 'reprocess'] as const)('batch %s', (kind) => {
  const scope = { id: 'operation', libraryId: 'library', workspaceId: 'workspace' }
  const batch = { ...scope, kind, total: 2 }
  const operation: AsyncOperationDetail = {
    ...scope,
    operationKind: `batch_${kind}_documents`,
    createdAt: '2026-10-01T12:00:00Z',
    status: 'ready',
    progress: { total: 2, completed: 2, failed: 0, inFlight: 0 },
  }
  const message = (change: Partial<AsyncOperationDetail>) =>
    batchMessage(batch, { ...operation, ...change }, t)

  it('requires a ready parent and a successful child for every selected document', () => {
    expect(batchMessage(batch, undefined, t).level).toBe('pending')
    expect(
      message({ status: 'accepted', progress: { total: 0, completed: 0, failed: 0, inFlight: 0 } }),
    ).toMatchObject({ level: 'pending', settled: 0 })
    expect(message({ status: 'processing' }).level).toBe('pending')
    expect(message({}).level).toBe('success')
    expect(message({ status: 'failed' }).level).toBe('warning')
    expect(message({ id: 'other' }).level).toBe('warning')
    expect(message({ workspaceId: 'other' }).level).toBe('warning')
    expect(message({ operationKind: 'other' }).level).toBe('warning')
    expect(message({ progress: { ...operation.progress, inFlight: 1 } }).level).toBe('warning')
    expect(message({ progress: { ...operation.progress, completed: 1, failed: 1 } }).level).toBe(
      'warning',
    )
  })

  it('keeps failures and missing children separate', () => {
    const progress = { total: 2, completed: 1, failed: 1, inFlight: 0 }
    expect(message({ status: 'failed', progress })).toMatchObject({
      level: 'warning',
      description: 'Failed: 1.',
    })
    expect(
      message({ status: 'failed', progress: { ...progress, completed: 0, failed: 2 } }),
    ).toMatchObject({
      level: 'error',
      description: 'Failed: 2.',
    })
    for (const status of ['failed', 'canceled', 'superseded'] as const) {
      const partial = message({ status, progress: { ...progress, total: 1, failed: 0 } })
      expect(partial.level).toBe('warning')
      expect(partial.description).toContain('Unconfirmed: 1.')
      expect(partial.description).not.toContain('Failed:')
    }
  })
})
