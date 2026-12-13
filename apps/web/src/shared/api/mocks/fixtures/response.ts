import type {
  DeliveryAttemptListPageResponse,
  IngestActivityResponse,
  SubscriptionListPageResponse,
  WebIngestRunReceipt,
} from '../../generated/types.gen'
import { catalogLibrary } from './catalog-library'
import iamSession from './iam-session'

export function jsonFixture(schema: string) {
  if (schema === 'SessionResponse') return iamSession()
  if (schema === 'SubscriptionListPageResponse' || schema === 'DeliveryAttemptListPageResponse') {
    return { items: [] } satisfies SubscriptionListPageResponse & DeliveryAttemptListPageResponse
  }
  if (schema === 'WebIngestRunReceipt') {
    return {
      libraryId: catalogLibrary().id,
      runId: 'web-run-demo',
      mode: 'single_page',
      runState: 'accepted',
      counts: {
        blocked: 0,
        canceled: 0,
        discovered: 1,
        duplicates: 0,
        eligible: 1,
        excluded: 0,
        failed: 0,
        processed: 0,
        processing: 0,
        queued: 1,
      },
    } satisfies WebIngestRunReceipt
  }
  if (schema === 'IngestActivityResponse') {
    return {
      averageSecondsLast15Minutes: null,
      completedLast15Minutes: 0,
      failedLast15Minutes: 0,
      generatedAt: new Date().toISOString(),
      libraries: [],
      oldestQueuedSeconds: null,
      paused: 0,
      queued: 0,
      running: 0,
      stages: [],
    } satisfies IngestActivityResponse
  }
  return {}
}
