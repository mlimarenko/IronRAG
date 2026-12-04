import type { TFunction } from 'i18next'

import { QUERY_ANSWER_UNVERIFIED } from '@/shared/api/query'

/** Terminal failures for which sending the same question again is not a recovery. */
function assistantFailureMessageKey(code: string | null | undefined): string | null {
  switch (code?.trim().toLowerCase()) {
    case 'query_provider_admission_refused':
      return 'assistant.modelAccessNotAllowed'
    case 'query_provider_allowance_exhausted':
    case 'query_provider_quota_exhausted':
      return 'assistant.modelCallLimitExhausted'
    case 'query_provider_request_rejected':
      return 'assistant.requestRejected'
    case 'query_cancelled':
      return 'assistant.turnCancelled'
    case QUERY_ANSWER_UNVERIFIED:
      return 'assistant.answerUnverified'
    default:
      return null
  }
}

export function assistantFailureMessage(
  code: string | null | undefined,
  t: TFunction,
): string | null {
  const key = assistantFailureMessageKey(code)
  return key ? t(key) : null
}
