import type { SetStateAction } from 'react'
import type { AssistantMessage } from '@/shared/types'
import type { AssistantTurnExecutionResponse } from '@/shared/api/query'
import { mapAssistantTurnToEvidence } from '@/features/assistant/model/assistantAdapter'
import type { AssistantEvidenceView } from '@/features/assistant/model/assistantAdapter'

export const EMPTY_MESSAGES: AssistantMessage[] = []

export function resolveStateAction<T>(action: SetStateAction<T>, previous: T): T {
  return typeof action === 'function' ? (action as (previousValue: T) => T)(previous) : action
}

export function createUserMessage(question: string, now: number): AssistantMessage {
  return {
    id: `m-${now}`,
    role: 'user',
    content: question,
    timestamp: new Date(now).toISOString(),
  }
}

export function createPendingAssistantMessage(now: number): AssistantMessage {
  return {
    id: `m-pending-${now}`,
    role: 'assistant',
    content: '',
    timestamp: new Date(now).toISOString(),
    pending: true,
    stopwatchStartMs: performance.now(),
  }
}

export function projectTurnElapsed(
  elapsedMs: number | undefined,
  stopwatchStartMs: number | undefined,
  atMs: number,
): number {
  return Math.max(0, elapsedMs ?? 0, atMs - (stopwatchStartMs ?? atMs))
}

// A faster server clock can move the display origin earlier, never later.
export function advanceTurnElapsed(
  message: AssistantMessage,
  reportedMs: number,
  observedAtMs: number,
): Pick<AssistantMessage, 'elapsedMs' | 'stopwatchStartMs'> {
  const elapsedMs = Math.max(message.elapsedMs ?? 0, reportedMs)
  return {
    elapsedMs,
    stopwatchStartMs: Math.min(message.stopwatchStartMs ?? observedAtMs, observedAtMs - elapsedMs),
  }
}

/** Matches the browser turn-stream budget in `query.ts` (`TURN_TIMEOUT_MS`). */
export const ASSISTANT_IN_PROGRESS_LIMIT_MS = 195_000

/**
 * Empty assistant content is in-progress only for the optimistic placeholder
 * or a server pending execution that still reports elapsed time. A finished
 * turn with an empty body is an outcome, not a spinner.
 */
export function isInProgressAssistantTurn(message: AssistantMessage): boolean {
  return message.pending === true && (message.elapsedMs ?? 0) < ASSISTANT_IN_PROGRESS_LIMIT_MS
}

export function matchesPendingAssistantMessage(
  message: AssistantMessage,
  pendingMessageId: string,
  executionId?: string | null,
): boolean {
  return (
    message.pending === true &&
    (message.id === pendingMessageId ||
      (executionId != null && message.executionId === executionId))
  )
}

export function sessionMessagesHydrationKey(
  sessionId: string,
  messages: readonly AssistantMessage[],
): string {
  return [
    sessionId,
    messages
      .map((message) =>
        [
          message.id,
          message.role,
          message.executionId ?? '',
          message.timestamp,
          message.content,
          message.failureCode ?? '',
          message.outcomeUnconfirmed === true ? '1' : '0',
          message.pending === true ? '1' : '0',
          isInProgressAssistantTurn(message) ? '1' : '0',
        ].join('\u001f'),
      )
      .join('\u001e'),
  ].join('\u001d')
}

/**
 * Active runtime wall-clock in milliseconds, measured entirely on the API
 * host. Lifecycle duration is never inferred from query or turn timestamps.
 */
export function serverTurnDurationMs(result: AssistantTurnExecutionResponse): number | undefined {
  const startIso = result.runtimeSummary?.acceptedAt
  const endIso = result.runtimeSummary?.completedAt
  if (!startIso || !endIso) return undefined

  const start = Date.parse(startIso)
  const end = Date.parse(endIso)
  return Number.isFinite(start) && Number.isFinite(end) && end >= start ? end - start : undefined
}

export function finalizedUserMessageFromResult(
  message: AssistantMessage,
  result: AssistantTurnExecutionResponse,
): AssistantMessage {
  return {
    ...message,
    id: result.execution?.requestTurnId ?? message.id,
    timestamp: result.runtimeSummary?.acceptedAt ?? message.timestamp,
  }
}

/**
 * Replaces the optimistic pending assistant message with the finalized turn.
 *
 * The optimistic user message is stamped with the *browser* clock at send time,
 * whereas the turn's authoritative timestamps come from the API host. Computing
 * "Reply: N s" as `serverAnswerTimestamp − browserUserTimestamp` therefore folds
 * any client↔server clock skew straight into the displayed latency (a lagging
 * browser clock inflates it). We instead carry the single-clock server duration
 * as `durationMs`, and restamp both the request and response messages from their
 * server turn timestamps so the two visible times stay mutually consistent and
 * match what a later history reload renders.
 */
export function applyTurnResultToMessages(
  messages: AssistantMessage[],
  pendingId: string,
  userId: string,
  result: AssistantTurnExecutionResponse,
  emptyAnswerText: string,
): AssistantMessage[] {
  const answerText = result.responseTurn?.contentText ?? emptyAnswerText
  const evidence = mapAssistantTurnToEvidence(result)
  const durationMs = serverTurnDurationMs(result)
  const answerTimestamp = result.runtimeSummary?.completedAt ?? result.responseTurn?.createdAt

  const executionId = result.execution?.id
  const pendingIndex = messages.findIndex((message) =>
    matchesPendingAssistantMessage(message, pendingId, executionId),
  )
  const userIndex = messages.findIndex(
    (message) =>
      message.role === 'user' &&
      (message.id === userId || message.id === result.execution?.requestTurnId),
  )

  return messages.map((message, index) => {
    if (index === pendingIndex) {
      return {
        id: result.responseTurn?.id ?? pendingId,
        role: 'assistant',
        content: answerText,
        timestamp: answerTimestamp ?? message.timestamp,
        ...(durationMs !== undefined ? { durationMs } : {}),
        executionId: result.responseTurn?.executionId ?? null,
        evidence,
      }
    }
    if (index === userIndex) {
      return finalizedUserMessageFromResult(message, result)
    }
    return message
  })
}

// The drawer has one row per returned reference. The server total also counts omitted rows.
export function countAvailableEvidenceRecords(message: AssistantMessage): number {
  const evidence = message.evidence as AssistantEvidenceView | undefined
  if (!evidence) return 0
  return (
    (evidence.chunkRefs?.length ?? 0) +
    evidence.segmentRefs.length +
    evidence.documentWindowRefs.length +
    evidence.factRefs.length +
    evidence.entityRefs.length +
    evidence.relationRefs.length
  )
}
