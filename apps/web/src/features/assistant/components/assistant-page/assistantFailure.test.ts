import { describe, expect, it } from 'vitest'
import type { TFunction } from 'i18next'

import { ApiError } from '@/shared/api/runtime'
import { AssistantTurnFailedError } from '@/shared/api/query'
import { classifyAssistantFailure } from './useAssistantSession'

const t = ((key: string) => key) as unknown as TFunction

describe('classifyAssistantFailure', () => {
  it('says what happened when the turn fails mid-stream', () => {
    // Every failure the assistant screen produces arrives this way, as a stream
    // event rather than as a problem response. Reading only the problem body
    // sent all of them to the generic apology, whose advice — try again — is
    // wrong for a library that is still indexing.
    const failure = classifyAssistantFailure(
      new AssistantTurnFailedError(
        'conflict: library content is still being indexed',
        'knowledge_not_ready',
      ),
      t,
    )

    expect(failure.inlineMessage).toBe('assistant.libraryContentUnavailableInline')
    expect(failure.unusableLibrary).toBe(true)
    expect(failure.canRetry).toBe(false)
  })

  it('still apologises for a reason it has no words for', () => {
    const failure = classifyAssistantFailure(
      new AssistantTurnFailedError('assistant turn stream failed unexpectedly', 'internal'),
      t,
    )

    expect(failure.inlineMessage).toBe('assistant.serverFailure')
    expect(failure.unusableLibrary).toBe(false)
  })

  it('reads the same code from a problem response', () => {
    const failure = classifyAssistantFailure(
      new ApiError(409, {
        type: 'about:blank',
        title: 'Knowledge Not Ready',
        status: 409,
        detail: 'library content is still being indexed',
        code: 'knowledge_not_ready',
      }),
      t,
    )

    expect(failure.inlineMessage).toBe('assistant.libraryContentUnavailableInline')
  })

  it('names a refused model admission as final and offers no retry', () => {
    const failure = classifyAssistantFailure(
      new AssistantTurnFailedError(
        'query provider admission was refused',
        'query_provider_admission_refused',
      ),
      t,
    )

    expect(failure.inlineMessage).toBe('assistant.modelAccessNotAllowed')
    expect(failure.canRetry).toBe(false)
    expect(failure.unusableLibrary).toBe(false)
  })

  it('names an unverified answer as final and offers no retry', () => {
    const failure = classifyAssistantFailure(
      new AssistantTurnFailedError(
        'answer could not be confirmed against the retrieved sources',
        'query_answer_unverified',
      ),
      t,
    )

    expect(failure.inlineMessage).toBe('assistant.answerUnverified')
    expect(failure.failureCode).toBe('query_answer_unverified')
    expect(failure.canRetry).toBe(false)
    expect(failure.unusableLibrary).toBe(false)
  })

  it('names an exhausted model allowance from a 503 problem response', () => {
    const failure = classifyAssistantFailure(
      new ApiError(503, {
        type: 'about:blank',
        title: 'Service Unavailable',
        status: 503,
        detail: 'query provider allowance is exhausted',
        code: 'query_provider_allowance_exhausted',
      }),
      t,
    )

    expect(failure.inlineMessage).toBe('assistant.modelCallLimitExhausted')
    expect(failure.canRetry).toBe(false)
  })

  it('does not display raw authorization problem details or offer retry', () => {
    const failure = classifyAssistantFailure(
      new ApiError(403, {
        status: 403,
        title: 'Forbidden',
        detail: 'diagnostic from the server',
        code: 'forbidden',
      }),
      t,
    )
    expect(failure.inlineMessage).toBe('assistant.requestNotAllowed')
    expect(failure.canRetry).toBe(false)
  })

  it('keeps retrying a temporary 503 that carries no final failure code', () => {
    const failure = classifyAssistantFailure(
      new ApiError(503, {
        type: 'about:blank',
        title: 'Service Unavailable',
        status: 503,
        detail: 'query dependency is unavailable',
        code: 'query_dependency_unavailable',
      }),
      t,
    )

    expect(failure.inlineMessage).toBe('assistant.temporarilyUnavailable')
    expect(failure.canRetry).toBe(true)
  })

  it('does not resolve inherited object keys as known failure codes', () => {
    for (const code of ['constructor', '__proto__', 'toString']) {
      const failure = classifyAssistantFailure(
        new AssistantTurnFailedError('assistant turn stream failed unexpectedly', code),
        t,
      )

      expect(failure.inlineMessage, code).toBe('assistant.serverFailure')
      expect(failure.canRetry, code).toBe(true)
    }
  })
})
