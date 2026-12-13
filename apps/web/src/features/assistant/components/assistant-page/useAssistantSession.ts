import { useCallback, useEffect, useMemo, useRef, useState, type SetStateAction } from 'react'
import { useMutation, useQuery, useQueryClient, type QueryKey } from '@tanstack/react-query'
import type { TFunction } from 'i18next'
import { toast } from 'sonner'
import {
  mapAssistantTurnToEvidence,
  mapAssistantMessage,
  mapAssistantSession,
} from '@/features/assistant/model/assistantAdapter'
import { assistantFailureMessage } from '@/features/assistant/model/assistantFailure'
import { queryApi, queries } from '@/shared/api'
import { getApiProblem, isDeniedQueryError } from '@/shared/api/runtime'
import type { AssistantSessionListItem, QuerySessionListResponse } from '@/shared/api/generated'
import { AssistantTurnFailedError, AssistantTurnOutcomeUnknownError } from '@/shared/api/query'
import type { AssistantTurnExecutionResponse, LlmContextDebugResponse } from '@/shared/api/query'
import { errorMessage } from '@/shared/lib/errorMessage'
import { trackEvent } from '@/shared/lib/telemetry/events'
import type {
  AssistantAgentActivityEvent,
  AssistantMessage,
  AssistantSession,
} from '@/shared/types'
import {
  advanceTurnElapsed,
  applyTurnResultToMessages,
  createPendingAssistantMessage,
  createUserMessage,
  finalizedUserMessageFromResult,
  EMPTY_MESSAGES,
  isInProgressAssistantTurn,
  matchesPendingAssistantMessage,
  resolveStateAction,
  sessionMessagesHydrationKey,
  serverTurnDurationMs,
} from './assistantPageState'

type UseAssistantSessionParams = {
  workspaceId: string | undefined
  libraryId: string | undefined
  t: TFunction
}

type SendQuestionOptions = {
  requiredSessionId?: string
  onSessionCreateFailure?: (message: string) => void
}

type SendQuestionVariables = {
  existingSessionId: string | null
  libraryId: string
  optimisticSessionId: string | null
  onSessionCreateFailure: SendQuestionOptions['onSessionCreateFailure']
  pendingMessage: AssistantMessage
  questionText: string
  target: { sessionId: string | null; executionId: string | null }
  requestScope: string
  sessionsQueryKey: QueryKey
  userMessage: AssistantMessage
  workspaceId: string
}

type SendQuestionResult = {
  pendingMessageId: string
  result: AssistantTurnExecutionResponse
  sessionId: string
}

type Transcript = {
  sessionId: string | null
  messages: AssistantMessage[]
}

type RetryableTurn = {
  sessionId: string
  requestScope: string
  pendingMessageId: string
  executionId: string | null
  question: string
}

const EMPTY_TRANSCRIPT: Transcript = { sessionId: null, messages: EMPTY_MESSAGES }

type RenameSessionVariables = {
  sessionId: string
  title: string
}

type LocalPendingTurn = {
  executionId: string | null
  optimisticSessionId: string | null
  pendingMessage: AssistantMessage
  requestTurnId: string | null
  requestScope: string
  sessionId: string | null
  userMessage: AssistantMessage
}

const ACTIVE_SESSION_STORAGE_PREFIX = 'ironrag.v1.assistant.active-session'
const ACTIVE_SESSION_POLL_INTERVAL_MS = 1000
const OPTIMISTIC_SESSION_PREFIX = 'optimistic-session-'

type AssistantFailurePresentation = {
  inlineMessage: string
  failureCode?: string
  canRetry: boolean
  unusableLibrary: boolean
  outcomeUnconfirmed?: true
}

export function classifyAssistantFailure(
  error: unknown,
  t: TFunction,
): AssistantFailurePresentation {
  if (error instanceof AssistantTurnOutcomeUnknownError) {
    return {
      inlineMessage: t('assistant.turnOutcomeUnconfirmed'),
      canRetry: false,
      unusableLibrary: false,
      outcomeUnconfirmed: true,
    }
  }
  const problem = getApiProblem(error)
  const terminalCode = error instanceof AssistantTurnFailedError ? error.code : undefined
  const code = (problem?.code ?? terminalCode)?.toLowerCase()
  const isKnowledgeUnavailable =
    code === 'knowledge_not_ready' || code === 'empty_library' || code === 'empty-library'
  if (isKnowledgeUnavailable) {
    return {
      inlineMessage: t('assistant.libraryContentUnavailableInline'),
      canRetry: false,
      unusableLibrary: true,
    }
  }
  const knownFailure = assistantFailureMessage(code, t)
  if (knownFailure && code) {
    return {
      inlineMessage: knownFailure,
      failureCode: code,
      canRetry: false,
      unusableLibrary: false,
    }
  }
  if (problem?.status === 503) {
    const message = t('assistant.temporarilyUnavailable')
    return { inlineMessage: message, canRetry: true, unusableLibrary: false }
  }
  if (problem && problem.status >= 400 && problem.status < 500) {
    return {
      inlineMessage:
        problem.status === 401 || problem.status === 403
          ? t('assistant.requestNotAllowed')
          : t('assistant.requestRejected'),
      canRetry: false,
      unusableLibrary: false,
    }
  }
  const message = t('assistant.serverFailure')
  return { inlineMessage: message, canRetry: true, unusableLibrary: false }
}

function activeSessionStorageKey(scopeKey: string | null): string | null {
  return scopeKey ? `${ACTIVE_SESSION_STORAGE_PREFIX}:${scopeKey}` : null
}

function readActiveSession(scopeKey: string | null): string | null {
  const key = activeSessionStorageKey(scopeKey)
  if (!key || typeof window === 'undefined') return null
  try {
    const raw = window.localStorage.getItem(key)
    const parsed: unknown = raw ? JSON.parse(raw) : null
    return typeof parsed === 'string' && parsed.length > 0 ? parsed : null
  } catch {
    return null
  }
}

function writeActiveSession(scopeKey: string | null, sessionId: string | null) {
  const key = activeSessionStorageKey(scopeKey)
  if (!key || typeof window === 'undefined') return
  try {
    if (sessionId?.startsWith(OPTIMISTIC_SESSION_PREFIX)) {
      window.localStorage.removeItem(key)
    } else if (sessionId) {
      window.localStorage.setItem(key, JSON.stringify(sessionId))
    } else {
      window.localStorage.removeItem(key)
    }
  } catch {
    // Persistence is optional; blocked or full storage must not break chat.
  }
}

function useScopedState<T>(
  scopeKey: string | null,
  initialValue: T,
): [T, (action: SetStateAction<T>) => void] {
  const [state, setState] = useState<{ scopeKey: string | null; value: T }>(() => ({
    scopeKey,
    value: initialValue,
  }))
  const value = state.scopeKey === scopeKey ? state.value : initialValue
  const setScopedState = useCallback(
    (action: SetStateAction<T>) => {
      setState((current) => {
        const previous = current.scopeKey === scopeKey ? current.value : initialValue
        return {
          scopeKey,
          value: resolveStateAction(action, previous),
        }
      })
    },
    [initialValue, scopeKey],
  )
  return [value, setScopedState]
}

/// Applies an item-level update to the session list page envelope the list
/// endpoint returns, keeping the cached shape identical to the wire shape.
function withSessionItems(
  current: QuerySessionListResponse | undefined,
  update: (items: AssistantSessionListItem[]) => AssistantSessionListItem[],
): QuerySessionListResponse {
  const items = update(current?.items ?? [])
  return { items, nextCursor: current?.nextCursor ?? null, total: items.length }
}

function withRenamedSession(
  current: QuerySessionListResponse | undefined,
  renamed: AssistantSessionListItem,
): QuerySessionListResponse {
  return withSessionItems(current, (items) =>
    items.map((session) => (session.id === renamed.id ? renamed : session)),
  )
}

function withoutSession(
  current: QuerySessionListResponse | undefined,
  sessionId: string,
): QuerySessionListResponse {
  return withSessionItems(current, (items) => items.filter((session) => session.id !== sessionId))
}

function withCreatedSession(
  current: QuerySessionListResponse | undefined,
  sessionItem: AssistantSessionListItem,
  optimisticSessionId: string | null,
): QuerySessionListResponse {
  return withSessionItems(current, (items) => [
    sessionItem,
    ...items.filter(
      (candidate) => candidate.id !== optimisticSessionId && candidate.id !== sessionItem.id,
    ),
  ])
}

/**
 * `elapsed_ms` has two meanings in the turn stream. On `working` and the
 * terminal `model_response` it is the turn's processing time; on
 * `tool_call_finished` it is the duration of that single tool call. Only the
 * former may move the answer stopwatch, otherwise every finished tool rewinds
 * the visible time to its own duration between progress reports.
 */
function turnElapsedMs(event: AssistantAgentActivityEvent): number | undefined {
  if (event.type !== 'working' && event.type !== 'model_response') return undefined
  const elapsedMs = event.elapsed_ms
  return typeof elapsedMs === 'number' && Number.isFinite(elapsedMs) && elapsedMs >= 0
    ? elapsedMs
    : undefined
}

function appendPendingActivity(
  message: AssistantMessage,
  event: AssistantAgentActivityEvent,
): AssistantMessage {
  const reportedMs = turnElapsedMs(event)
  return {
    ...message,
    ...(reportedMs !== undefined ? advanceTurnElapsed(message, reportedMs, performance.now()) : {}),
    activityEvents: [...(message.activityEvents ?? []), event].slice(-24),
  }
}

function appendActivityToPendingMessage(
  messages: AssistantMessage[],
  pendingMessageId: string,
  confirmedExecutionId: string | null,
  event: AssistantAgentActivityEvent,
): AssistantMessage[] {
  return messages.map((message) =>
    matchesPendingAssistantMessage(message, pendingMessageId, confirmedExecutionId)
      ? appendPendingActivity(message, event)
      : message,
  )
}

function isCurrentDebugRequest(
  requestId: number,
  currentRequestId: number,
  requestSession: string | null,
  activeSession: string | null,
): boolean {
  return requestId === currentRequestId && requestSession === activeSession
}

function hasPendingAssistantTurn(messages: AssistantMessage[]): boolean {
  return messages.some(isInProgressAssistantTurn)
}

function mergeHydratedMessagesWithLocalPendingTurn(
  messages: AssistantMessage[],
  sessionId: string,
  requestScope: string | null,
  pendingTurn: LocalPendingTurn | null,
  currentMessages: AssistantMessage[],
): AssistantMessage[] {
  if (
    pendingTurn?.requestScope !== requestScope ||
    (pendingTurn?.sessionId !== sessionId && pendingTurn?.optimisticSessionId !== sessionId)
  )
    return messages
  if (messages.some((message) => message.id === pendingTurn.pendingMessage.id)) {
    return messages
  }

  const localPending =
    currentMessages.find((message) =>
      matchesPendingAssistantMessage(
        message,
        pendingTurn.pendingMessage.id,
        pendingTurn.executionId,
      ),
    ) ?? pendingTurn.pendingMessage
  const hasRequest =
    pendingTurn.requestTurnId !== null &&
    messages.some((message) => message.role === 'user' && message.id === pendingTurn.requestTurnId)
  const hasResponse =
    pendingTurn.executionId !== null &&
    messages.some(
      (message) => message.role === 'assistant' && message.executionId === pendingTurn.executionId,
    )
  if (hasResponse) {
    if (!pendingTurn.pendingMessage.pending) {
      return messages.map((message) =>
        matchesPendingAssistantMessage(
          message,
          pendingTurn.pendingMessage.id,
          pendingTurn.executionId,
        )
          ? pendingTurn.pendingMessage
          : message,
      )
    }
    // The first history refresh can return the accepted execution before the
    // stream has finished. Keep the progress and events already shown instead
    // of replacing them with the bare server placeholder.
    const hydrationAtMs = performance.now()
    let merged = false
    const withProgress = messages.map((message) => {
      if (
        message.role !== 'assistant' ||
        message.executionId !== pendingTurn.executionId ||
        message.pending !== true
      ) {
        return message
      }
      merged = true
      return {
        ...message,
        ...advanceTurnElapsed(localPending, message.elapsedMs ?? 0, hydrationAtMs),
        ...(localPending.activityEvents?.length
          ? { activityEvents: localPending.activityEvents }
          : {}),
      }
    })
    return merged ? withProgress : messages
  }
  return [...messages, ...(hasRequest ? [] : [pendingTurn.userMessage]), localPending]
}

function finalizedAssistantMessageFromResult(
  pendingMessage: AssistantMessage,
  result: AssistantTurnExecutionResponse,
  emptyAnswerText: string,
): AssistantMessage {
  const durationMs = serverTurnDurationMs(result)
  return {
    id: result.responseTurn?.id ?? pendingMessage.id,
    role: 'assistant',
    content: result.responseTurn?.contentText ?? emptyAnswerText,
    timestamp:
      result.runtimeSummary?.completedAt ??
      result.responseTurn?.createdAt ??
      pendingMessage.timestamp,
    ...(durationMs !== undefined ? { durationMs } : {}),
    executionId: result.responseTurn?.executionId ?? null,
    evidence: mapAssistantTurnToEvidence(result),
  }
}

function isOptionalDebugSnapshotMiss(error: unknown): boolean {
  if (typeof error !== 'object' || error === null || !('status' in error)) {
    return false
  }
  return error.status === 404
}

export function useAssistantSession({ workspaceId, libraryId, t }: UseAssistantSessionParams) {
  const queryClient = useQueryClient()
  const libraryScopeKey = workspaceId && libraryId ? `${workspaceId}:${libraryId}` : null
  const [activeSession, setActiveSessionState] = useScopedState<string | null>(
    libraryScopeKey,
    null,
  )
  const [transcript, setTranscript] = useScopedState<Transcript>(libraryScopeKey, EMPTY_TRANSCRIPT)
  const transcriptMatches = transcript.sessionId === activeSession
  const messages = transcriptMatches ? transcript.messages : EMPTY_MESSAGES
  const messagesRef = useRef<AssistantMessage[]>(EMPTY_MESSAGES)
  useEffect(() => {
    messagesRef.current = messages
  }, [messages])
  const setMessagesFor = useCallback(
    (sessionId: string | null, action: SetStateAction<AssistantMessage[]>) =>
      setTranscript((current) => ({
        sessionId,
        messages: resolveStateAction(
          action,
          current.sessionId === sessionId ? current.messages : EMPTY_MESSAGES,
        ),
      })),
    [setTranscript],
  )
  const [retryable, setRetryable] = useScopedState<RetryableTurn | null>(libraryScopeKey, null)
  const retryMessageId =
    retryable?.sessionId === activeSession && retryable?.requestScope === libraryScopeKey
      ? (messages.find(
          (message) =>
            message.failureCode === 'request_failed' &&
            Boolean(message.content) &&
            (message.id === retryable.pendingMessageId ||
              (retryable.executionId !== null && message.executionId === retryable.executionId)),
        )?.id ?? null)
      : null
  const [libraryContentUnavailable, setLibraryContentUnavailable] = useScopedState(
    libraryScopeKey,
    false,
  )
  const [sessionSearch, setSessionSearch] = useScopedState(libraryScopeKey, '')
  const [debugContext, setDebugContext] = useScopedState<LlmContextDebugResponse | null>(
    libraryScopeKey,
    null,
  )
  const [debugLoadingId, setDebugLoadingId] = useScopedState<string | null>(libraryScopeKey, null)
  const [debugError, setDebugError] = useScopedState<string | null>(libraryScopeKey, null)
  const [debugErrorExecutionId, setDebugErrorExecutionId] = useScopedState<string | null>(
    libraryScopeKey,
    null,
  )
  const [localPendingTurn, setLocalPendingTurn] = useScopedState<LocalPendingTurn | null>(
    libraryScopeKey,
    null,
  )
  const libraryScopeRef = useRef<string | null>(libraryScopeKey)
  const activeSessionRef = useRef<string | null>(activeSession)
  const debugRequestRef = useRef(0)
  const debugRequestsInFlightRef = useRef<Set<string>>(new Set())
  const unavailableDebugExecutionsRef = useRef<Set<string>>(new Set())
  const executingScopesRef = useRef<Set<string>>(new Set())
  const [executingScopes, setExecutingScopes] = useState<ReadonlySet<string>>(() => new Set())
  const hydratedSessionRef = useRef<string | null>(null)
  const isScopeExecuting = useCallback(
    (scopeKey: string | null) => scopeKey !== null && executingScopesRef.current.has(scopeKey),
    [],
  )
  const setScopeExecuting = useCallback((scopeKey: string | null, executing: boolean) => {
    if (scopeKey === null) return
    const scopes = executingScopesRef.current
    if (scopes.has(scopeKey) === executing) return
    const next = new Set(scopes)
    if (executing) next.add(scopeKey)
    else next.delete(scopeKey)
    executingScopesRef.current = next
    setExecutingScopes(next)
  }, [])
  const isExecuting = libraryScopeKey !== null && executingScopes.has(libraryScopeKey)
  const sessionHasPendingAssistantTurn = useMemo(
    () => hasPendingAssistantTurn(messages),
    [messages],
  )

  const setActiveSession = useCallback(
    (action: SetStateAction<string | null>) => {
      setActiveSessionState((current) => {
        const next = resolveStateAction(action, current)
        writeActiveSession(libraryScopeKey, next)
        return next
      })
    },
    [libraryScopeKey, setActiveSessionState],
  )

  const resetConversation = useCallback(() => {
    activeSessionRef.current = null
    hydratedSessionRef.current = null
    setActiveSession(null)
    setTranscript(EMPTY_TRANSCRIPT)
    setLocalPendingTurn(null)
    setRetryable(null)
  }, [setActiveSession, setLocalPendingTurn, setRetryable, setTranscript])

  useEffect(() => {
    libraryScopeRef.current = libraryScopeKey
  }, [libraryScopeKey])

  useEffect(() => {
    const storedSessionId = readActiveSession(libraryScopeKey)
    hydratedSessionRef.current = null
    activeSessionRef.current = storedSessionId
    setActiveSessionState(storedSessionId)
  }, [libraryScopeKey, setActiveSessionState])

  useEffect(() => {
    activeSessionRef.current = activeSession
    debugRequestRef.current += 1
    setDebugContext(null)
    setDebugError(null)
    setDebugErrorExecutionId(null)
    setDebugLoadingId(null)
  }, [activeSession, setDebugContext, setDebugError, setDebugErrorExecutionId, setDebugLoadingId])

  const sessionsQueryOptions = queries.listQuerySessionsOptions({
    path: { libraryId: libraryId ?? '' },
  })

  const {
    data: sessionsData,
    error: sessionsError,
    isLoading: sessionsLoading,
    refetch: refetchSessions,
  } = useQuery({
    ...sessionsQueryOptions,
    enabled: !!libraryId && !!libraryScopeKey,
  })

  useEffect(() => {
    if (sessionsError) {
      toast.error(errorMessage(sessionsError, t('assistant.loadSessionsFailed')))
    }
  }, [sessionsError, t])

  const activeSessionIsOptimistic = activeSession?.startsWith(OPTIMISTIC_SESSION_PREFIX) ?? false

  const {
    data: sessionData,
    error: sessionError,
    refetch: refetchSession,
  } = useQuery({
    ...queries.getQuerySessionOptions({
      path: { sessionId: activeSession ?? '' },
    }),
    enabled: !!activeSession && !activeSessionIsOptimistic && !!libraryScopeKey,
    refetchInterval: sessionHasPendingAssistantTurn ? ACTIVE_SESSION_POLL_INTERVAL_MS : false,
    refetchIntervalInBackground: false,
    refetchOnWindowFocus: true,
  })
  const sessionLoadError =
    activeSession !== null &&
    sessionError !== null &&
    (!sessionData || isDeniedQueryError(sessionError))

  useEffect(() => {
    if (!activeSession) {
      hydratedSessionRef.current = null
      return
    }
    if (sessionLoadError) {
      hydratedSessionRef.current = null
      queueMicrotask(() => {
        if (hydratedSessionRef.current !== null || activeSessionRef.current !== activeSession)
          return
        setMessagesFor(null, EMPTY_MESSAGES)
        setLocalPendingTurn(null)
        setRetryable(null)
      })
      return
    }
    if (!sessionData) return
    const data = sessionData
    if (
      data.session.id !== activeSession ||
      data.session.libraryId !== libraryId ||
      data.session.workspaceId !== workspaceId
    )
      return
    const sessionId = activeSession
    const hydratedMessages = data.messages.map(mapAssistantMessage)
    const nextMessages = mergeHydratedMessagesWithLocalPendingTurn(
      hydratedMessages,
      sessionId,
      libraryScopeKey,
      localPendingTurn,
      messagesRef.current,
    )
    const hydrationKey = sessionMessagesHydrationKey(sessionId, nextMessages)
    if (hydratedSessionRef.current === hydrationKey) return
    hydratedSessionRef.current = hydrationKey
    queueMicrotask(() => {
      if (hydratedSessionRef.current === hydrationKey && activeSessionRef.current === sessionId) {
        setMessagesFor(sessionId, (current) =>
          mergeHydratedMessagesWithLocalPendingTurn(
            hydratedMessages,
            sessionId,
            libraryScopeKey,
            localPendingTurn,
            current,
          ),
        )
      }
    })
  }, [
    activeSession,
    libraryId,
    libraryScopeKey,
    localPendingTurn,
    sessionData,
    sessionLoadError,
    setLocalPendingTurn,
    setMessagesFor,
    setRetryable,
    workspaceId,
  ])

  const sessions = useMemo<AssistantSession[]>(() => {
    if (!sessionsData || !libraryId) return []
    return sessionsData.items
      .map(mapAssistantSession)
      .filter((session) => session.libraryId === libraryId)
  }, [libraryId, sessionsData])

  const renameSessionMutation = useMutation({
    mutationKey: ['assistant', 'rename-session', libraryId],
    mutationFn: ({ sessionId, title }: RenameSessionVariables) =>
      queryApi.renameSession(sessionId, title),
    onSuccess: (renamed) => {
      queryClient.setQueryData<QuerySessionListResponse>(sessionsQueryOptions.queryKey, (current) =>
        withRenamedSession(current, renamed),
      )
    },
    onError: (error) => {
      toast.error(
        t('assistant.mutations.renameSession.failed', {
          error: errorMessage(error, t('assistant.unknownError')),
        }),
      )
    },
    onSettled: async () => {
      await queryClient.invalidateQueries({ queryKey: sessionsQueryOptions.queryKey })
    },
  })
  const { isPending: isRenameSessionPending, mutate: mutateRenameSession } = renameSessionMutation

  const deleteSessionMutation = useMutation({
    mutationKey: ['assistant', 'delete-session', libraryId],
    mutationFn: (sessionId: string) => queryApi.deleteSession(sessionId),
    onSuccess: (_result, sessionId) => {
      queryClient.setQueryData<QuerySessionListResponse>(sessionsQueryOptions.queryKey, (current) =>
        withoutSession(current, sessionId),
      )
      queryClient.removeQueries({
        queryKey: queries.getQuerySessionOptions({ path: { sessionId } }).queryKey,
      })
      if (activeSessionRef.current === sessionId) {
        resetConversation()
        setLibraryContentUnavailable(false)
      }
    },
    onError: (error) => {
      toast.error(
        t('assistant.mutations.deleteSession.failed', {
          error: errorMessage(error, t('assistant.unknownError')),
        }),
      )
    },
    onSettled: async () => {
      await queryClient.invalidateQueries({ queryKey: sessionsQueryOptions.queryKey })
    },
  })
  const { isPending: isDeleteSessionPending, mutate: mutateDeleteSession } = deleteSessionMutation

  const renameSession = useCallback(
    (sessionId: string, rawTitle: string) => {
      const title = rawTitle.trim()
      if (!title || isScopeExecuting(libraryScopeRef.current) || isRenameSessionPending) return
      mutateRenameSession({ sessionId, title })
    },
    [isRenameSessionPending, isScopeExecuting, mutateRenameSession],
  )

  const deleteSession = useCallback(
    (sessionId: string) => {
      if (isScopeExecuting(libraryScopeRef.current) || isDeleteSessionPending) return
      mutateDeleteSession(sessionId)
    },
    [isDeleteSessionPending, isScopeExecuting, mutateDeleteSession],
  )

  useEffect(() => {
    if (
      !sessionsData ||
      !activeSession ||
      activeSessionIsOptimistic ||
      activeSessionRef.current !== activeSession
    )
      return
    if (sessions.some((session) => session.id === activeSession)) return
    resetConversation()
  }, [activeSession, activeSessionIsOptimistic, resetConversation, sessions, sessionsData])

  const sendQuestionMutation = useMutation<SendQuestionResult, unknown, SendQuestionVariables>({
    mutationKey: ['assistant', 'send-turn', libraryId],
    scope: { id: `assistant:send-turn:${libraryScopeKey ?? 'none'}` },
    mutationFn: async (variables) => {
      let sessionId = variables.existingSessionId
      if (!sessionId) {
        const session = await queryApi.createSession(variables.workspaceId, variables.libraryId)
        sessionId = session.id
        variables.target.sessionId = sessionId
        const sessionItem: AssistantSessionListItem = {
          ...session,
          title: session.title || variables.questionText,
          turnCount: 1,
        }
        if (
          libraryScopeRef.current === variables.requestScope &&
          activeSessionRef.current === variables.optimisticSessionId
        ) {
          hydratedSessionRef.current = sessionId
          activeSessionRef.current = sessionId
          setActiveSession(sessionId)
          setTranscript((current) =>
            current.sessionId === variables.optimisticSessionId
              ? { ...current, sessionId }
              : current,
          )
          setLocalPendingTurn((current) =>
            current?.pendingMessage.id === variables.pendingMessage.id
              ? { ...current, sessionId }
              : current,
          )
        }
        queryClient.setQueryData<QuerySessionListResponse>(variables.sessionsQueryKey, (current) =>
          withCreatedSession(current, sessionItem, variables.optimisticSessionId),
        )
      }

      const result = await queryApi.createTurnStream(
        sessionId,
        variables.questionText,
        (event) => {
          if (
            libraryScopeRef.current !== variables.requestScope ||
            activeSessionRef.current !== sessionId
          ) {
            return
          }
          setMessagesFor(sessionId, (current) =>
            appendActivityToPendingMessage(
              current,
              variables.pendingMessage.id,
              variables.target.executionId,
              event,
            ),
          )
        },
        (executionId) => {
          variables.target.executionId = executionId
          if (libraryScopeRef.current !== variables.requestScope) return
          setLocalPendingTurn((current) =>
            current?.pendingMessage.id === variables.pendingMessage.id
              ? { ...current, executionId }
              : current,
          )
        },
      )

      return {
        pendingMessageId: variables.pendingMessage.id,
        result,
        sessionId,
      }
    },
    onMutate: async (variables) => {
      trackEvent('query_submitted', { feature: 'assistant' })
      await queryClient.cancelQueries({ queryKey: variables.sessionsQueryKey })
      if (
        libraryScopeRef.current !== variables.requestScope ||
        activeSessionRef.current !== variables.existingSessionId
      )
        return

      if (variables.optimisticSessionId) {
        activeSessionRef.current = variables.optimisticSessionId
        setActiveSession(variables.optimisticSessionId)
        queryClient.setQueryData<QuerySessionListResponse>(variables.sessionsQueryKey, (current) =>
          withSessionItems(current, (items) => [
            {
              conversationState: 'active',
              createdAt: variables.userMessage.timestamp,
              id: variables.optimisticSessionId as string,
              libraryId: variables.libraryId,
              title: variables.questionText,
              turnCount: 1,
              updatedAt: variables.userMessage.timestamp,
              workspaceId: variables.workspaceId,
            },
            ...items,
          ]),
        )
      }

      setMessagesFor(variables.existingSessionId ?? variables.optimisticSessionId, (current) => [
        ...current,
        variables.userMessage,
        variables.pendingMessage,
      ])
      setLocalPendingTurn({
        executionId: null,
        optimisticSessionId: variables.optimisticSessionId,
        pendingMessage: variables.pendingMessage,
        requestTurnId: null,
        requestScope: variables.requestScope,
        sessionId: variables.existingSessionId ?? variables.optimisticSessionId,
        userMessage: variables.userMessage,
      })
      setRetryable(null)
    },
    onSuccess: async ({ pendingMessageId, result, sessionId }, variables) => {
      await queryClient.invalidateQueries({
        queryKey: queries.getQuerySessionOptions({
          path: { sessionId },
        }).queryKey,
      })
      if (
        libraryScopeRef.current === variables.requestScope &&
        activeSessionRef.current === sessionId
      ) {
        setMessagesFor(sessionId, (current) =>
          applyTurnResultToMessages(
            current,
            pendingMessageId,
            variables.userMessage.id,
            result,
            t('assistant.noResponseGenerated'),
          ),
        )
        setLocalPendingTurn((current) =>
          current?.pendingMessage.id === pendingMessageId
            ? {
                ...current,
                executionId: result.execution.id,
                requestTurnId: result.execution.requestTurnId ?? null,
                userMessage: finalizedUserMessageFromResult(current.userMessage, result),
                pendingMessage: finalizedAssistantMessageFromResult(
                  current.pendingMessage,
                  result,
                  t('assistant.noResponseGenerated'),
                ),
                sessionId,
              }
            : current,
        )
        setRetryable(null)
      }
    },
    onError: (err, variables) => {
      const failure = classifyAssistantFailure(err, t)
      const { sessionId, executionId } = variables.target
      const optimisticId = variables.optimisticSessionId
      if (sessionId === null && optimisticId !== null) {
        queryClient.setQueryData<QuerySessionListResponse>(variables.sessionsQueryKey, (current) =>
          current ? withoutSession(current, optimisticId) : current,
        )
        if (
          libraryScopeRef.current === variables.requestScope &&
          activeSessionRef.current === optimisticId
        ) {
          resetConversation()
          variables.onSessionCreateFailure?.(failure.inlineMessage)
        }
        return
      }
      if (
        sessionId === null ||
        libraryScopeRef.current !== variables.requestScope ||
        activeSessionRef.current !== sessionId
      )
        return

      const failedReply = (message: AssistantMessage): AssistantMessage => ({
        ...message,
        content: failure.failureCode ? '' : failure.inlineMessage,
        pending: false,
        ...(executionId ? { executionId } : {}),
        ...(failure.outcomeUnconfirmed
          ? { outcomeUnconfirmed: true }
          : { failureCode: failure.failureCode ?? 'request_failed' }),
      })
      const pendingMessageId = variables.pendingMessage.id
      const isOwnPending = (message: AssistantMessage) =>
        matchesPendingAssistantMessage(message, pendingMessageId, executionId)
      setMessagesFor(sessionId, (current) =>
        current.map((message) => (isOwnPending(message) ? failedReply(message) : message)),
      )
      setLocalPendingTurn((current) =>
        current?.pendingMessage.id === pendingMessageId
          ? {
              ...current,
              pendingMessage: failedReply(messages.find(isOwnPending) ?? current.pendingMessage),
            }
          : current,
      )
      setRetryable(
        failure.canRetry
          ? {
              sessionId,
              requestScope: variables.requestScope,
              pendingMessageId,
              executionId,
              question: variables.questionText,
            }
          : null,
      )
      setLibraryContentUnavailable(failure.unusableLibrary)
    },
    onSettled: async (_data, _err, variables) => {
      setScopeExecuting(variables ? variables.requestScope : libraryScopeRef.current, false)
      if (variables) {
        await queryClient.invalidateQueries({ queryKey: variables.sessionsQueryKey })
      }
      if (!variables || libraryScopeRef.current === variables.requestScope) {
        await refetchSessions()
      }
    },
  })
  const { mutate: mutateSendQuestion } = sendQuestionMutation

  const selectSession = useCallback(
    (sessionId: string) => {
      if (isScopeExecuting(libraryScopeRef.current)) return
      const sessionExists = sessions.some(
        (candidate) => candidate.id === sessionId && candidate.libraryId === libraryId,
      )
      if (!sessionExists || activeSessionRef.current === sessionId) return
      activeSessionRef.current = sessionId
      setActiveSession(sessionId)
      setLocalPendingTurn(null)
      setRetryable(null)
    },
    [isScopeExecuting, libraryId, sessions, setActiveSession, setLocalPendingTurn, setRetryable],
  )

  const newSession = useCallback(() => {
    if (isScopeExecuting(libraryScopeRef.current)) return
    resetConversation()
  }, [isScopeExecuting, resetConversation])

  const openDebugFor = useCallback(
    async (executionId: string) => {
      if (unavailableDebugExecutionsRef.current.has(executionId)) {
        setDebugContext(null)
        setDebugError(t('assistant.llmContextUnavailable'))
        setDebugErrorExecutionId(executionId)
        setDebugLoadingId(null)
        return
      }
      if (debugRequestsInFlightRef.current.has(executionId)) return

      debugRequestsInFlightRef.current.add(executionId)
      const requestId = debugRequestRef.current + 1
      debugRequestRef.current = requestId
      const requestSession = activeSessionRef.current
      const isCurrentRequest = () =>
        isCurrentDebugRequest(
          requestId,
          debugRequestRef.current,
          requestSession,
          activeSessionRef.current,
        )

      setDebugLoadingId(executionId)
      setDebugError(null)
      setDebugErrorExecutionId(null)
      try {
        const snapshot = await queryApi.getExecutionLlmContext(executionId)
        if (!isCurrentRequest()) return
        setDebugContext(snapshot)
        setDebugError(null)
        setDebugErrorExecutionId(null)
      } catch (err: unknown) {
        if (!isCurrentRequest()) return
        const snapshotMissing = isOptionalDebugSnapshotMiss(err)
        const message = snapshotMissing
          ? t('assistant.llmContextUnavailable')
          : errorMessage(err, t('assistant.llmContextUnavailable'))
        if (snapshotMissing) unavailableDebugExecutionsRef.current.add(executionId)
        setDebugContext(null)
        setDebugError(message)
        setDebugErrorExecutionId(executionId)
        if (!snapshotMissing) toast.error(message)
      } finally {
        debugRequestsInFlightRef.current.delete(executionId)
        if (isCurrentRequest()) setDebugLoadingId(null)
      }
    },
    [setDebugContext, setDebugError, setDebugErrorExecutionId, setDebugLoadingId, t],
  )

  const canSend =
    transcriptMatches &&
    !sessionLoadError &&
    !isExecuting &&
    !sessionHasPendingAssistantTurn &&
    (activeSession === null || sessions.some((session) => session.id === activeSession))
  const sendQuestion = useCallback(
    (
      rawQuestion: string,
      { requiredSessionId, onSessionCreateFailure }: SendQuestionOptions = {},
    ): boolean => {
      const questionText = rawQuestion.trim()
      const currentSessionId = activeSessionRef.current
      if (
        !questionText ||
        !workspaceId ||
        !libraryId ||
        !libraryScopeKey ||
        !canSend ||
        currentSessionId !== activeSession ||
        libraryScopeRef.current !== libraryScopeKey ||
        isScopeExecuting(libraryScopeKey) ||
        (requiredSessionId !== undefined && requiredSessionId !== currentSessionId)
      ) {
        return false
      }

      const existingSessionId = currentSessionId
      const requestScope = libraryScopeKey
      setScopeExecuting(requestScope, true)
      const now = Date.now()
      const pendingMessage = createPendingAssistantMessage(now)

      mutateSendQuestion({
        existingSessionId,
        libraryId,
        optimisticSessionId: existingSessionId ? null : `${OPTIMISTIC_SESSION_PREFIX}${now}`,
        onSessionCreateFailure,
        pendingMessage,
        questionText,
        target: { sessionId: existingSessionId, executionId: null },
        requestScope,
        sessionsQueryKey: sessionsQueryOptions.queryKey,
        userMessage: createUserMessage(questionText, now),
        workspaceId,
      })

      return true
    },
    [
      activeSession,
      canSend,
      isScopeExecuting,
      libraryId,
      libraryScopeKey,
      mutateSendQuestion,
      sessionsQueryOptions.queryKey,
      setScopeExecuting,
      workspaceId,
    ],
  )

  const retryQuestion = useCallback(
    (messageId: string): boolean => {
      if (!retryable || retryMessageId !== messageId) return false
      return sendQuestion(retryable.question, { requiredSessionId: retryable.sessionId })
    },
    [retryMessageId, retryable, sendQuestion],
  )

  return {
    activeSession,
    canSend,
    debugContext,
    debugError,
    debugErrorExecutionId,
    debugLoadingId,
    deleteSession,
    isExecuting: isExecuting || sessionHasPendingAssistantTurn,
    isSessionMutationPending: isRenameSessionPending || isDeleteSessionPending,
    libraryContentUnavailable,
    messages: sessionLoadError ? EMPTY_MESSAGES : messages,
    newSession,
    openDebugFor,
    renameSession,
    retryMessageId: sessionLoadError ? null : retryMessageId,
    retryQuestion,
    selectSession,
    sessionSearch,
    sessionLoading: activeSession !== null && !transcriptMatches && !sessionLoadError,
    sessionLoadError,
    sessionsError,
    sessionsLoading,
    sessions,
    setSessionSearch,
    refetchSession,
    refetchSessions,
    sendQuestion,
  }
}
