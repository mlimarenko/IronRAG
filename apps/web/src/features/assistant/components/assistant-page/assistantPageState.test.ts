import { describe, expect, it } from 'vitest'

import type { AssistantTurnExecutionResponse } from '@/shared/api/query'
import type { AssistantMessage } from '@/shared/types'
import type { AssistantEvidenceView } from '@/features/assistant/model/assistantAdapter'

import {
  advanceTurnElapsed,
  applyTurnResultToMessages,
  ASSISTANT_IN_PROGRESS_LIMIT_MS,
  countAvailableEvidenceRecords,
  createPendingAssistantMessage,
  createUserMessage,
  isInProgressAssistantTurn,
  sessionMessagesHydrationKey,
  serverTurnDurationMs,
} from './assistantPageState'

it('does not count the wait for session creation against the stream timeout', () => {
  const pending = createPendingAssistantMessage(0)
  const now = performance.now() + 30_000 + 170_000
  const working = { ...pending, ...advanceTurnElapsed(pending, 170_000, now) }
  expect(isInProgressAssistantTurn(working)).toBe(true)
  expect(working.elapsedMs).toBe(170_000)
  const expired = advanceTurnElapsed(working, ASSISTANT_IN_PROGRESS_LIMIT_MS, now + 25_000)
  expect(isInProgressAssistantTurn({ ...working, ...expired })).toBe(false)
})

function turnResult(): AssistantTurnExecutionResponse {
  return {
    chunkReferences: [],
    entityReferences: [],
    preparedSegmentReferences: [],
    documentWindowReferences: [],
    relationReferences: [],
    technicalFactReferences: [],
    runtimeStageSummaries: [],
    verificationState: 'verified',
    verificationWarnings: [],
    responseTurn: {
      contentText: 'Durable answer',
      conversationId: 'session-1',
      createdAt: '2026-08-09T10:00:04Z',
      executionId: 'execution-1',
      id: 'answer-1',
      turnIndex: 2,
      turnKind: 'assistant',
    },
    runtimeSummary: {
      acceptedAt: '2026-08-09T10:00:01Z',
      completedAt: '2026-08-09T10:00:04Z',
    },
  } as unknown as AssistantTurnExecutionResponse
}

describe('assistant page turn state', () => {
  it('uses the server runtime clock for the displayed answer duration', () => {
    const result = turnResult()
    expect(serverTurnDurationMs(result)).toBe(3_000)

    const user = createUserMessage('Question', Date.parse('2026-08-09T09:58:00Z'))
    const pending = createPendingAssistantMessage(Date.parse('2026-08-09T09:58:00Z'))
    const messages = applyTurnResultToMessages(
      [user, pending],
      pending.id,
      user.id,
      result,
      'No answer',
    )

    expect(messages[0]?.timestamp).toBe('2026-08-09T10:00:01Z')
    expect(messages[1]?.timestamp).toBe('2026-08-09T10:00:04Z')
    expect(messages[1]?.durationMs).toBe(3_000)
  })
})

describe('isInProgressAssistantTurn', () => {
  it('treats the optimistic local placeholder as in progress', () => {
    expect(isInProgressAssistantTurn(createPendingAssistantMessage(1))).toBe(true)
  })

  it('treats a server pending placeholder with elapsed time as in progress', () => {
    expect(
      isInProgressAssistantTurn({
        id: 'execution-1',
        role: 'assistant',
        content: '',
        timestamp: '2026-08-19T00:00:00Z',
        elapsedMs: 12_345,
        pending: true,
        executionId: 'execution-1',
      }),
    ).toBe(true)
  })

  it('does not treat a finished empty assistant turn as in progress', () => {
    expect(
      isInProgressAssistantTurn({
        id: 'answer-1',
        role: 'assistant',
        content: '',
        timestamp: '2026-08-19T00:00:00Z',
        executionId: 'execution-1',
      }),
    ).toBe(false)
  })

  it('does not treat a stale pending placeholder as still running', () => {
    expect(
      isInProgressAssistantTurn({
        id: 'execution-1',
        role: 'assistant',
        content: '',
        timestamp: '2026-08-19T00:00:00Z',
        elapsedMs: ASSISTANT_IN_PROGRESS_LIMIT_MS,
        pending: true,
        executionId: 'execution-1',
      }),
    ).toBe(false)
  })
})

function evidenceMessage(evidence: Partial<AssistantEvidenceView> = {}): AssistantMessage {
  return {
    id: 'answer-1',
    role: 'assistant',
    content: 'Durable answer',
    timestamp: '2026-08-09T10:00:04Z',
    evidence: {
      answerDisposition: 'non_terminal',
      chunkRefs: [],
      clarification: { answerCandidates: [], question: null, required: false },
      entityRefs: [],
      factRefs: [],
      referenceSummary: null,
      relationRefs: [],
      segmentRefs: [],
      documentWindowRefs: [],
      verificationState: 'verified',
      verificationWarnings: [],
      ...evidence,
    },
  }
}

function chunkRefs(count: number): AssistantEvidenceView['chunkRefs'] {
  return Array.from({ length: count }, (_, index) => ({
    chunkId: `chunk-${index + 1}`,
    executionId: 'execution-1',
    rank: index + 1,
    score: 0.5,
    sectionPath: [],
    documentTitle: `Citation ${index + 1}`,
  }))
}

describe('countAvailableEvidenceRecords', () => {
  it('counts the records returned to the drawer rather than the server total', () => {
    const message = evidenceMessage({
      chunkRefs: chunkRefs(15),
      referenceSummary: { returnedCount: 15, totalCount: 27, truncated: true },
    })

    expect(countAvailableEvidenceRecords(message)).toBe(15)
  })

  it('counts facts and relations when the server sends no reference summary', () => {
    const message = evidenceMessage({
      chunkRefs: chunkRefs(1),
      segmentRefs: [
        {
          segmentId: 'segment-1',
          revisionId: 'revision-1',
          documentId: 'document-1',
          documentName: 'Document one',
          documentTitle: null,
          sourceUri: null,
          sourceAccess: null,
          segmentOrdinal: 1,
          excerpt: '',
          relevance: 0.5,
        },
      ],
      factRefs: [{ factKind: 'date', value: '2026-08-09', confidence: 0.5, documentName: '' }],
      entityRefs: [
        { entityId: 'entity-1', label: 'Entity one', type: 'concept', relevance: 0.5 },
        { entityId: 'entity-2', label: 'Entity two', type: 'concept', relevance: 0.5 },
      ],
      relationRefs: [
        {
          sourceLabel: 'Entity one',
          targetLabel: 'Entity two',
          relation: 'mentions',
          weight: 0.5,
        },
      ],
    })

    expect(countAvailableEvidenceRecords(message)).toBe(6)
  })

  it('does not announce records the server did not return', () => {
    const message = evidenceMessage({
      referenceSummary: { returnedCount: 0, totalCount: 27, truncated: true },
    })

    expect(countAvailableEvidenceRecords(message)).toBe(0)
  })
})

describe('sessionMessagesHydrationKey', () => {
  it('ignores ticking elapsedMs so a pending poll does not look like a new conversation', () => {
    const first = {
      id: 'execution-1',
      role: 'assistant' as const,
      content: '',
      timestamp: '2026-08-19T00:00:00Z',
      elapsedMs: 1_000,
      pending: true,
      executionId: 'execution-1',
    }
    const later = { ...first, elapsedMs: 2_000 }
    expect(sessionMessagesHydrationKey('session-1', [first])).toBe(
      sessionMessagesHydrationKey('session-1', [later]),
    )
  })

  it('changes when a pending placeholder goes stale', () => {
    const pending = {
      id: 'execution-1',
      role: 'assistant' as const,
      content: '',
      timestamp: '2026-08-19T00:00:00Z',
      elapsedMs: 1_000,
      pending: true,
      executionId: 'execution-1',
    }
    const stale = { ...pending, elapsedMs: ASSISTANT_IN_PROGRESS_LIMIT_MS }
    expect(sessionMessagesHydrationKey('session-1', [pending])).not.toBe(
      sessionMessagesHydrationKey('session-1', [stale]),
    )
  })
})
