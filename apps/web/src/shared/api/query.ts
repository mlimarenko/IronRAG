import { Query } from './generated'
import { readExecutionDetail } from './queryExecutionDetail'
import { readCreatedSession } from './querySession'
import { ApiError, readApiErrorBody, unwrap } from './runtime'
import { currentSessionEpoch, reportUnauthorizedResponse } from './sessionLifecycle'
import type {
  AssistantExecutionDetail,
  AssistantHydratedConversation,
  AssistantSessionListItem,
  AssistantSystemPromptResponse,
  LlmContextSnapshot,
} from './generated'
import type { AssistantAgentActivityEvent } from '@/shared/types'

export type AssistantTurnExecutionResponse = AssistantExecutionDetail
export type LlmContextDebugResponse = LlmContextSnapshot

/** Backend agent turns are capped at 180s; browser budgets leave shutdown headroom. */
const TURN_TIMEOUT_MS = 195_000
const STREAM_RECOVERY_TIMEOUT_MS = 195_000
const STREAM_RECOVERY_INTERVAL_MS = 1_000

type AssistantTurnActivityHandler = (event: AssistantAgentActivityEvent) => void

/** A terminal failure confirmed by the stream or the accepted execution. */
export class AssistantTurnFailedError extends Error {
  constructor(
    message: string,
    readonly code: string,
  ) {
    super(message)
    this.name = 'AssistantTurnFailedError'
  }
}

export class AssistantTurnOutcomeUnknownError extends Error {
  constructor(cause: unknown) {
    super('Assistant turn outcome could not be confirmed', { cause })
    this.name = 'AssistantTurnOutcomeUnknownError'
  }
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

function readAssistantTurnBlock(
  block: string,
  onActivity?: AssistantTurnActivityHandler,
): AssistantTurnExecutionResponse | null {
  const data = block
    .split(/\r?\n/)
    .filter((line) => line.startsWith('data:'))
    .map((line) => line.slice(5).trimStart())
    .join('\n')
    .trim()
  if (!data) return null

  const payload: unknown = JSON.parse(data)
  if (isRecord(payload)) {
    const { type, code, message, event, detail } = payload
    if (type === 'activity' && isRecord(event) && typeof event.type === 'string') {
      onActivity?.(event as AssistantAgentActivityEvent)
      return null
    }
    if (type === 'completed') return readExecutionDetail(detail)
    if (
      type === 'failed' &&
      typeof code === 'string' &&
      code.trim() &&
      typeof message === 'string' &&
      message.trim()
    ) {
      throw new AssistantTurnFailedError(message, code)
    }
  }
  throw new Error('Invalid assistant turn event')
}

async function requireAssistantTurnStreamBody(
  response: Response,
  issuingEpoch: number,
): Promise<ReadableStream<Uint8Array>> {
  if (!response.ok) {
    // A dead session must end the stream here, not leave the assistant
    // retrying against a door that is closed.
    reportUnauthorizedResponse(response.status, issuingEpoch)
    throw new ApiError(response.status, await readApiErrorBody(response))
  }
  if (!response.body) {
    throw new Error('Assistant stream response has no body')
  }
  return response.body
}

async function readAssistantTurnStream(
  response: Response,
  issuingEpoch: number,
  onActivity?: AssistantTurnActivityHandler,
): Promise<AssistantTurnExecutionResponse> {
  const reader = (await requireAssistantTurnStreamBody(response, issuingEpoch)).getReader()
  const decoder = new TextDecoder()
  let buffer = ''

  for (;;) {
    const { value, done } = await reader.read()
    buffer += decoder.decode(value ?? new Uint8Array(), { stream: !done })
    const blocks = buffer.split(/\r?\n\r?\n/)
    buffer = blocks.pop() ?? ''

    for (const block of blocks) {
      const completed = readAssistantTurnBlock(block, onActivity)
      if (completed) return completed
    }

    if (done) break
  }

  const completed = readAssistantTurnBlock(buffer, onActivity)
  if (completed) return completed
  throw new Error('Assistant stream ended before completion')
}

function delay(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms))
}

const TERMINAL_ANSWER_STATES: ReadonlySet<string> = new Set(['completed', 'recovered'])
const TERMINAL_NO_ANSWER_STATES: ReadonlySet<string> = new Set(['failed', 'canceled'])
export const QUERY_ANSWER_UNVERIFIED = 'query_answer_unverified'

const QUERY_EXECUTION_ID_HEADER = 'x-ironrag-query-execution-id'
const UUID_PATTERN = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/

type DurableAssistantTurn =
  | { kind: 'answer'; detail: AssistantTurnExecutionResponse }
  | { kind: 'failed'; code: typeof QUERY_ANSWER_UNVERIFIED }
  | { kind: 'pending' }
  | { kind: 'no-answer' }

function isTerminalExecutionState(state: string): boolean {
  return TERMINAL_ANSWER_STATES.has(state) || TERMINAL_NO_ANSWER_STATES.has(state)
}

function readQueryExecutionId(response: Response): string | null {
  const raw = response.headers.get(QUERY_EXECUTION_ID_HEADER)?.trim().toLowerCase()
  if (!raw || !UUID_PATTERN.test(raw)) return null
  return raw
}

function matchDurableAssistantTurn(
  detail: AssistantTurnExecutionResponse,
  sessionId: string,
  executionId: string,
): DurableAssistantTurn {
  const execution = detail.execution
  if (execution.id !== executionId || execution.conversationId !== sessionId) {
    return { kind: 'no-answer' }
  }
  const requestTurn = detail.requestTurn
  const requestTurnId = execution.requestTurnId
  if (
    !requestTurnId ||
    requestTurn?.id !== requestTurnId ||
    requestTurn.conversationId !== sessionId ||
    requestTurn.turnKind !== 'user'
  ) {
    return { kind: 'no-answer' }
  }
  const state = execution.lifecycleState
  const responseTurn = detail.responseTurn
  const responseTurnId = execution.responseTurnId
  if (
    state === 'failed' &&
    execution.failureCode === QUERY_ANSWER_UNVERIFIED &&
    responseTurn == null &&
    responseTurnId == null
  ) {
    return { kind: 'failed', code: execution.failureCode }
  }
  const responseLinked =
    !!responseTurnId &&
    responseTurn?.id === responseTurnId &&
    responseTurn.turnKind === 'assistant' &&
    responseTurn.conversationId === sessionId &&
    responseTurn.executionId === executionId &&
    responseTurn.contentText.trim().length > 0
  if (!responseLinked) {
    return isTerminalExecutionState(state) ? { kind: 'no-answer' } : { kind: 'pending' }
  }
  if (TERMINAL_ANSWER_STATES.has(state)) return { detail, kind: 'answer' }
  if (TERMINAL_NO_ANSWER_STATES.has(state)) return { kind: 'no-answer' }
  return { kind: 'pending' }
}

function retryUnobservedExecution(error: unknown, observed: boolean): boolean {
  return !observed && error instanceof ApiError && error.status === 404
}

function requireRecoverableMatch(match: DurableAssistantTurn): void {
  if (match.kind === 'failed') {
    throw new AssistantTurnFailedError('The execution has no verified answer', match.code)
  }
}

async function recoverAssistantExecution(
  sessionId: string,
  executionId: string,
): Promise<AssistantTurnExecutionResponse | null> {
  const deadline = Date.now() + STREAM_RECOVERY_TIMEOUT_MS
  const signal = AbortSignal.timeout(STREAM_RECOVERY_TIMEOUT_MS)
  let observed = false
  while (!signal.aborted && Date.now() < deadline) {
    let detail: AssistantTurnExecutionResponse
    try {
      detail = await queryApi.getExecution(executionId, signal)
    } catch (error: unknown) {
      if (signal.aborted) return null
      // The stream headers can arrive before the execution row is committed.
      if (retryUnobservedExecution(error, observed)) {
        await delay(STREAM_RECOVERY_INTERVAL_MS)
        continue
      }
      throw error
    }
    observed = true
    const match = matchDurableAssistantTurn(detail, sessionId, executionId)
    requireRecoverableMatch(match)
    if (match.kind === 'answer') return match.detail
    // A terminal turn that does not carry the linked answer cannot be resolved
    // by waiting; surface the transport failure.
    if (match.kind === 'no-answer') return null
    await delay(STREAM_RECOVERY_INTERVAL_MS)
  }
  return null
}

/**
 * A turn the server accepted can lose its stream in the transport, before or
 * after the first activity frame, and the browser then cannot tell whether the
 * turn ran. Recovery is therefore allowed for any failure after an accepted
 * HTTP response, but never for a rejection the server actually sent and never
 * for a deliberate backend failure event.
 */
function canRecoverAssistantTurn(error: unknown): boolean {
  return !(error instanceof AssistantTurnFailedError) && !(error instanceof ApiError)
}

async function recoverAcceptedTurn(sessionId: string, executionId: string) {
  try {
    return await recoverAssistantExecution(sessionId, executionId)
  } catch (error: unknown) {
    if (
      error instanceof AssistantTurnFailedError ||
      (error instanceof ApiError && (error.status === 401 || error.status === 403))
    ) {
      throw error
    }
    throw new AssistantTurnOutcomeUnknownError(error)
  }
}

async function createAssistantTurnStreamRequest(
  sessionId: string,
  contentText: string,
  onAccepted: (executionId: string) => void,
  onActivity?: AssistantTurnActivityHandler,
): Promise<AssistantTurnExecutionResponse> {
  const issuingEpoch = currentSessionEpoch()
  const response = await fetch(`/v1/query/sessions/${sessionId}/turns`, {
    body: JSON.stringify({ contentText }),
    credentials: 'include',
    headers: {
      Accept: 'text/event-stream',
      'Content-Type': 'application/json',
    },
    method: 'POST',
    signal: AbortSignal.timeout(TURN_TIMEOUT_MS),
  })
  const executionId = readQueryExecutionId(response)
  if (response.ok && executionId) onAccepted(executionId)
  return readAssistantTurnStream(response, issuingEpoch, onActivity)
}

export const queryApi = {
  listSessions: (params: { workspaceId: string; libraryId: string }) =>
    Query.listQuerySessions({ path: { libraryId: params.libraryId } }).then(
      (result): AssistantSessionListItem[] => unwrap(result).items,
    ),
  createSession: async (workspaceId: string, libraryId: string) => {
    const result = await Query.createQuerySession({ path: { libraryId }, body: {} })
    const session = unwrap(result)
    return readCreatedSession(result.response?.status, session, workspaceId, libraryId)
  },
  renameSession: (sessionId: string, title: string) =>
    Query.renameQuerySession({ body: { title }, path: { sessionId } }).then(
      (result): AssistantSessionListItem => unwrap(result),
    ),
  deleteSession: (sessionId: string) =>
    Query.deleteQuerySession({ path: { sessionId } }).then((result) => {
      unwrap(result)
    }),
  getSession: (sessionId: string) =>
    Query.getQuerySession({ path: { sessionId } }).then((result): AssistantHydratedConversation =>
      unwrap(result),
    ),
  createTurnStream: async (
    sessionId: string,
    contentText: string,
    onActivity?: AssistantTurnActivityHandler,
    onAccepted?: (executionId: string) => void,
  ) => {
    let acceptedExecutionId: string | null = null
    try {
      return await createAssistantTurnStreamRequest(
        sessionId,
        contentText,
        (executionId) => {
          acceptedExecutionId = executionId
          onAccepted?.(executionId)
        },
        onActivity,
      )
    } catch (error: unknown) {
      if (!canRecoverAssistantTurn(error)) throw error
      if (acceptedExecutionId) {
        const recovered = await recoverAcceptedTurn(sessionId, acceptedExecutionId)
        if (recovered) return recovered
      }
      // A lost stream is not evidence that the original POST did not run.
      throw new AssistantTurnOutcomeUnknownError(error)
    }
  },
  getExecution: (executionId: string, signal?: AbortSignal) =>
    Query.getQueryExecution({ path: { executionId }, signal: signal ?? null }).then((result) =>
      readExecutionDetail(unwrap(result)),
    ),
  getExecutionLlmContext: (executionId: string) =>
    Query.getQueryExecutionLlmContext({ path: { executionId } }).then(
      (result): LlmContextDebugResponse => unwrap(result),
    ),
  getAssistantSystemPrompt: (libraryId?: string) =>
    Query.getAssistantSystemPrompt({
      query: libraryId !== undefined ? { libraryId } : {},
    }).then((result): AssistantSystemPromptResponse => unwrap(result)),
}
