import { act, renderHook, waitFor } from '@testing-library/react'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import type { ReactNode } from 'react'
import type { TFunction } from 'i18next'
import { afterEach, expect, it, vi } from 'vitest'
import { queryApi, queries } from '@/shared/api'
import type { AssistantHydratedConversation } from '@/shared/api/generated'
import { client as apiClient } from '@/shared/api/generated/client.gen'
import type { AssistantTurnExecutionResponse } from '@/shared/api/query'
import { ApiError } from '@/shared/api/runtime'
import { projectTurnElapsed } from './assistantPageState'
import { useAssistantSession } from './useAssistantSession'

const sessionId = 'session-1'
const executionId = '0192f0aa-0000-7000-8000-000000000003'
const session = {
  id: sessionId,
  libraryId: 'library-1',
  workspaceId: 'workspace-1',
  title: 'Q',
  conversationState: 'active',
  createdAt: '2026-05-13T00:00:00Z',
  updatedAt: '2026-05-13T00:00:00Z',
  turnCount: 2,
}
const oldHistory: AssistantHydratedConversation = {
  session,
  messages: [
    { id: 'q1', role: 'user', content: 'Q', timestamp: '2026-05-13T00:00:00Z' },
    {
      id: 'a1',
      role: 'assistant',
      content: 'A1',
      executionId: 'old',
      timestamp: '2026-05-13T00:00:01Z',
    },
  ],
}

afterEach(() => {
  apiClient.setConfig({ baseUrl: '' })
  vi.restoreAllMocks()
  vi.unstubAllGlobals()
  localStorage.clear()
})

it('keeps a repeated local question while an accepted stream recovers from a pre-frame drop', async () => {
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false, staleTime: Infinity } },
  })
  const listKey = queries.listQuerySessionsOptions({ path: { libraryId: 'library-1' } }).queryKey
  const sessionKey = queries.getQuerySessionOptions({ path: { sessionId } }).queryKey
  client.setQueryData(listKey, { items: [session], nextCursor: null, total: 1 })
  client.setQueryData(sessionKey, oldHistory)
  localStorage.setItem(
    'ironrag.v1.assistant.active-session:workspace-1:library-1',
    JSON.stringify(sessionId),
  )
  let finish!: (value: AssistantTurnExecutionResponse) => void
  const recovery = new Promise<AssistantTurnExecutionResponse>((resolve) => {
    finish = resolve
  })
  const getExecution = vi.spyOn(queryApi, 'getExecution').mockReturnValue(recovery)
  const fetchMock = vi.fn().mockResolvedValue(
    new Response(
      new ReadableStream({
        pull() {
          throw new Error('stream dropped')
        },
      }),
      { status: 200, headers: { 'x-ironrag-query-execution-id': executionId } },
    ),
  )
  vi.stubGlobal('fetch', fetchMock)
  const wrapper = ({ children }: { children: ReactNode }) => (
    <QueryClientProvider client={client}>{children}</QueryClientProvider>
  )
  const { result } = renderHook(
    () =>
      useAssistantSession({
        workspaceId: 'workspace-1',
        libraryId: 'library-1',
        t: ((key: string) => key) as TFunction,
      }),
    { wrapper },
  )
  await waitFor(() => expect(result.current.messages.map((m) => m.content)).toEqual(['Q', 'A1']))
  const browserClock = vi.spyOn(Date, 'now').mockReturnValue(Date.parse('2026-05-13T05:59:00Z'))
  act(() => {
    expect(result.current.sendQuestion('Q')).toBe(true)
  })
  browserClock.mockRestore()
  await waitFor(() =>
    expect(getExecution).toHaveBeenCalledWith(executionId, expect.any(AbortSignal)),
  )
  act(() => {
    client.setQueryData(sessionKey, {
      ...oldHistory,
      messages: oldHistory.messages.map((message) => ({
        ...message,
        timestamp: '2026-05-13T00:00:02Z',
      })),
    })
  })
  await waitFor(() => expect(result.current.messages[0]?.timestamp).toBe('2026-05-13T00:00:02Z'))
  await waitFor(() =>
    expect(result.current.messages.map((m) => m.content)).toEqual(['Q', 'A1', 'Q', '']),
  )
  act(() => {
    client.setQueryData(sessionKey, {
      ...oldHistory,
      messages: [
        ...oldHistory.messages,
        { id: 'q2', role: 'user', content: 'Q', timestamp: '2026-05-13T00:00:03Z' },
        {
          id: executionId,
          role: 'assistant',
          content: '',
          executionId,
          elapsedMs: 100,
          timestamp: '2026-05-13T00:00:04Z',
        },
      ],
    })
  })
  await waitFor(() =>
    expect(result.current.messages.map((m) => m.id)).toEqual(['q1', 'a1', 'q2', executionId]),
  )
  const detail = {
    execution: {
      id: executionId,
      conversationId: sessionId,
      requestTurnId: 'q2',
      responseTurnId: 'a2',
      lifecycleState: 'completed',
    },
    requestTurn: { id: 'q2', conversationId: sessionId, turnKind: 'user', contentText: 'Q' },
    responseTurn: {
      id: 'a2',
      conversationId: sessionId,
      turnKind: 'assistant',
      executionId,
      contentText: 'A2',
    },
    runtimeSummary: {
      acceptedAt: '2026-05-13T13:00:00Z',
      completedAt: '2026-05-13T13:00:04Z',
    },
    chunkReferences: [],
    entityReferences: [],
    preparedSegmentReferences: [],
    documentWindowReferences: [],
    relationReferences: [],
    technicalFactReferences: [],
    runtimeStageSummaries: [],
    verificationState: 'verified',
    verificationWarnings: [],
  } as unknown as AssistantTurnExecutionResponse
  await act(async () => {
    finish(detail)
  })
  await waitFor(() =>
    expect(result.current.messages.map((m) => m.content)).toEqual(['Q', 'A1', 'Q', 'A2']),
  )
  act(() => {
    client.setQueryData(sessionKey, {
      ...oldHistory,
      messages: oldHistory.messages.map((message) => ({
        ...message,
        timestamp: '2026-05-13T00:00:06Z',
      })),
    })
  })
  await waitFor(() => expect(result.current.messages[0]?.timestamp).toBe('2026-05-13T00:00:06Z'))
  expect(result.current.messages[2]).toMatchObject({
    id: 'q2',
    timestamp: '2026-05-13T13:00:00Z',
  })
  expect(result.current.messages[3]).toMatchObject({
    id: 'a2',
    timestamp: '2026-05-13T13:00:04Z',
  })
  act(() => {
    client.setQueryData<AssistantHydratedConversation>(sessionKey, {
      ...oldHistory,
      messages: [
        ...oldHistory.messages.map((message) => ({
          ...message,
          timestamp: '2026-05-13T00:00:05Z',
        })),
        { id: 'q2', role: 'user', content: 'Q', timestamp: '2026-05-13T13:00:00Z' },
        {
          id: executionId,
          role: 'assistant',
          content: '',
          executionId,
          elapsedMs: 100,
          timestamp: '2026-05-13T13:00:00Z',
        },
      ],
    })
  })
  await waitFor(() => expect(result.current.messages[0]?.timestamp).toBe('2026-05-13T00:00:05Z'))
  expect(result.current.messages.map((m) => [m.id, m.content])).toEqual([
    ['q1', 'Q'],
    ['a1', 'A1'],
    ['q2', 'Q'],
    ['a2', 'A2'],
  ])
  act(() => {
    client.setQueryData(sessionKey, {
      ...oldHistory,
      messages: [
        ...oldHistory.messages,
        { id: 'q2', role: 'user', content: 'Q', timestamp: '2026-05-13T00:00:03Z' },
        {
          id: 'a2',
          role: 'assistant',
          content: 'A2',
          executionId,
          timestamp: '2026-05-13T00:00:04Z',
        },
      ],
    })
  })
  await waitFor(() =>
    expect(result.current.messages.map((m) => m.id)).toEqual(['q1', 'a1', 'q2', 'a2']),
  )
  expect(fetchMock).toHaveBeenCalledTimes(1)
  expect(getExecution).toHaveBeenCalledTimes(1)
})

it('keeps streamed activity visible after a history refresh confirms the accepted turn', async () => {
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false, staleTime: Infinity } },
  })
  const listKey = queries.listQuerySessionsOptions({ path: { libraryId: 'library-1' } }).queryKey
  const sessionKey = queries.getQuerySessionOptions({ path: { sessionId } }).queryKey
  client.setQueryData(listKey, { items: [session], nextCursor: null, total: 1 })
  client.setQueryData(sessionKey, oldHistory)
  localStorage.setItem(
    'ironrag.v1.assistant.active-session:workspace-1:library-1',
    JSON.stringify(sessionId),
  )
  let stream!: ReadableStreamDefaultController<Uint8Array>
  const fetchMock = vi.fn().mockResolvedValue(
    new Response(
      new ReadableStream({
        start(controller) {
          stream = controller
        },
      }),
      { status: 200, headers: { 'x-ironrag-query-execution-id': executionId } },
    ),
  )
  vi.stubGlobal('fetch', fetchMock)
  const wrapper = ({ children }: { children: ReactNode }) => (
    <QueryClientProvider client={client}>{children}</QueryClientProvider>
  )
  const { result } = renderHook(
    () =>
      useAssistantSession({
        workspaceId: 'workspace-1',
        libraryId: 'library-1',
        t: ((key: string) => key) as TFunction,
      }),
    { wrapper },
  )
  await waitFor(() => expect(result.current.messages.map((m) => m.content)).toEqual(['Q', 'A1']))
  act(() => {
    expect(result.current.sendQuestion('Q')).toBe(true)
  })
  await waitFor(() => expect(fetchMock).toHaveBeenCalledTimes(1))
  await waitFor(() =>
    expect(result.current.messages.map((m) => m.content)).toEqual(['Q', 'A1', 'Q', '']),
  )

  const streamFrame = async (event: Record<string, unknown>) => {
    await act(async () => {
      stream.enqueue(
        new TextEncoder().encode(`data: ${JSON.stringify({ type: 'activity', event })}\n\n`),
      )
    })
  }

  // Progress shown before the first history refresh must survive the switch to
  // the server message id.
  await streamFrame({ type: 'working', elapsed_ms: 3_000 })
  await streamFrame({ type: 'tool_call_started', iteration: 1, tool_name: 'search' })
  await waitFor(() => {
    const pending = result.current.messages.at(-1)
    expect(pending?.elapsedMs).toBeGreaterThanOrEqual(3_000)
    expect(pending?.activityEvents?.map((event) => event.type)).toEqual([
      'working',
      'tool_call_started',
    ])
  })

  // The history poll confirms the accepted execution while the stream is still
  // open, so the optimistic placeholder gives way to the server message id.
  act(() => {
    client.setQueryData(sessionKey, {
      ...oldHistory,
      messages: [
        ...oldHistory.messages,
        { id: 'q2', role: 'user', content: 'Q', timestamp: '2026-05-13T00:00:03Z' },
        {
          id: executionId,
          role: 'assistant',
          content: '',
          executionId,
          elapsedMs: 100,
          timestamp: '2026-05-13T00:00:04Z',
        },
      ],
    })
  })
  await waitFor(() =>
    expect(result.current.messages.map((m) => m.id)).toEqual(['q1', 'a1', 'q2', executionId]),
  )

  const replaced = result.current.messages.at(-1)
  expect(replaced?.executionId).toBe(executionId)
  expect(replaced?.elapsedMs).toBeGreaterThanOrEqual(3_000)
  expect(replaced?.activityEvents?.map((event) => event.type)).toEqual([
    'working',
    'tool_call_started',
  ])

  // The stream has not finished: the next activity frame must still reach the
  // confirmed placeholder instead of being dropped with the old local id.
  await streamFrame({ type: 'working', elapsed_ms: 4_200 })
  await waitFor(() => {
    const answer = result.current.messages[result.current.messages.length - 1]
    expect(answer?.elapsedMs).toBe(4_200)
    expect(answer?.activityEvents?.map((event) => event.type)).toEqual([
      'working',
      'tool_call_started',
      'working',
    ])
  })

  const detail = {
    execution: {
      id: executionId,
      conversationId: sessionId,
      requestTurnId: 'q2',
      responseTurnId: 'a2',
      lifecycleState: 'completed',
    },
    requestTurn: { id: 'q2', conversationId: sessionId, turnKind: 'user', contentText: 'Q' },
    responseTurn: {
      id: 'a2',
      conversationId: sessionId,
      turnKind: 'assistant',
      executionId,
      contentText: 'A2',
    },
    runtimeSummary: {
      acceptedAt: '2026-05-13T13:00:00Z',
      completedAt: '2026-05-13T13:00:04Z',
    },
    chunkReferences: [],
    entityReferences: [],
    preparedSegmentReferences: [],
    documentWindowReferences: [],
    relationReferences: [],
    technicalFactReferences: [],
    runtimeStageSummaries: [],
    verificationState: 'verified',
    verificationWarnings: [],
  } as unknown as AssistantTurnExecutionResponse
  await act(async () => {
    stream.enqueue(
      new TextEncoder().encode(`data: ${JSON.stringify({ type: 'completed', detail })}\n\n`),
    )
    stream.close()
  })
  await waitFor(() =>
    expect(result.current.messages.map((m) => m.content)).toEqual(['Q', 'A1', 'Q', 'A2']),
  )
  expect(result.current.messages.map((m) => m.id)).toEqual(['q1', 'a1', 'q2', 'a2'])
  expect(fetchMock).toHaveBeenCalledTimes(1)
})

it('keeps the answer clock on turn time when tool calls finish between progress reports', async () => {
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false, staleTime: Infinity } },
  })
  const listKey = queries.listQuerySessionsOptions({ path: { libraryId: 'library-1' } }).queryKey
  const sessionKey = queries.getQuerySessionOptions({ path: { sessionId } }).queryKey
  client.setQueryData(listKey, { items: [session], nextCursor: null, total: 1 })
  client.setQueryData(sessionKey, oldHistory)
  localStorage.setItem(
    'ironrag.v1.assistant.active-session:workspace-1:library-1',
    JSON.stringify(sessionId),
  )
  let stream!: ReadableStreamDefaultController<Uint8Array>
  const fetchMock = vi.fn().mockResolvedValue(
    new Response(
      new ReadableStream({
        start(controller) {
          stream = controller
        },
      }),
      { status: 200, headers: { 'x-ironrag-query-execution-id': executionId } },
    ),
  )
  vi.stubGlobal('fetch', fetchMock)
  const wrapper = ({ children }: { children: ReactNode }) => (
    <QueryClientProvider client={client}>{children}</QueryClientProvider>
  )
  const { result } = renderHook(
    () =>
      useAssistantSession({
        workspaceId: 'workspace-1',
        libraryId: 'library-1',
        t: ((key: string) => key) as TFunction,
      }),
    { wrapper },
  )
  await waitFor(() => expect(result.current.messages.map((m) => m.content)).toEqual(['Q', 'A1']))
  act(() => {
    expect(result.current.sendQuestion('Q')).toBe(true)
  })
  await waitFor(() =>
    expect(result.current.messages.map((m) => m.content)).toEqual(['Q', 'A1', 'Q', '']),
  )

  const pendingAnswer = () => result.current.messages.at(-1)
  const streamActivity = async (event: Record<string, unknown>) => {
    await act(async () => {
      stream.enqueue(
        new TextEncoder().encode(`data: ${JSON.stringify({ type: 'activity', event })}\n\n`),
      )
    })
  }
  const observed: Array<number | undefined> = []
  const record = async (event: Record<string, unknown>) => {
    await streamActivity(event)
    const answer = pendingAnswer()
    observed.push(projectTurnElapsed(answer?.elapsedMs, answer?.stopwatchStartMs, nowMs))
  }

  const startedAtMs = pendingAnswer()?.stopwatchStartMs ?? performance.now()
  let nowMs = startedAtMs
  const clock = vi.spyOn(performance, 'now').mockImplementation(() => nowMs)
  // A real turn interleaves periodic `working` totals with tool-call
  // completions. `elapsed_ms` on `tool_call_finished` is that tool call's own
  // duration (1, 16, 18 and 3 seconds here), never the turn clock.
  await record({ type: 'started', deadline_ms: 180_000 })
  // The first server report arrives after a long local wait and carries only
  // one second. The visible clock must keep the local wait instead of resetting.
  nowMs = startedAtMs + 7_000
  await record({ type: 'working', elapsed_ms: 1_000 })
  nowMs = startedAtMs + 7_200
  await record({ type: 'working', elapsed_ms: 40_000 })
  // After a stream pause a frame can still carry a value measured before the
  // last one. It must not rewind the clock.
  nowMs = startedAtMs + 9_200
  await record({ type: 'working', elapsed_ms: 39_000 })
  nowMs = startedAtMs + 9_500
  await record({ type: 'tool_call_started', iteration: 1, tool_name: 'search' })
  nowMs = startedAtMs + 10_000
  await record({ type: 'tool_call_finished', iteration: 1, tool_name: 'search', elapsed_ms: 1_000 })
  nowMs = startedAtMs + 10_000
  await record({ type: 'working', elapsed_ms: 43_000 })
  nowMs = startedAtMs + 11_000
  await record({ type: 'tool_call_finished', iteration: 1, tool_name: 'graph', elapsed_ms: 16_000 })
  nowMs = startedAtMs + 12_000
  await record({
    type: 'model_request',
    iteration: 2,
    provider_kind: 'openai',
    model_name: 'chat',
  })
  nowMs = startedAtMs + 13_000
  await record({
    type: 'tool_call_finished',
    iteration: 2,
    tool_name: 'verify',
    elapsed_ms: 18_000,
  })
  nowMs = startedAtMs + 14_000
  await record({ type: 'working', elapsed_ms: 48_000 })
  nowMs = startedAtMs + 15_000
  await record({
    type: 'tool_call_finished',
    iteration: 2,
    tool_name: 'persist',
    elapsed_ms: 3_000,
  })
  clock.mockRestore()

  expect(observed.map((value) => (value === undefined ? value : Math.round(value)))).toEqual([
    0, 7_000, 40_000, 42_000, 42_300, 42_800, 43_000, 44_000, 45_000, 46_000, 48_000, 49_000,
  ])
  expect(pendingAnswer()?.activityEvents?.map((event) => event.type)).toEqual([
    'started',
    'working',
    'working',
    'working',
    'tool_call_started',
    'tool_call_finished',
    'working',
    'tool_call_finished',
    'model_request',
    'tool_call_finished',
    'working',
    'tool_call_finished',
  ])
})

it.each([
  {
    outcome: 'terminal failure',
    data: { type: 'failed', code: 'internal_error', message: 'boom' },
    message: 'assistant.serverFailure',
    unconfirmed: false,
  },
  {
    outcome: 'unconfirmed result',
    data: {},
    message: 'assistant.turnOutcomeUnconfirmed',
    unconfirmed: true,
  },
  {
    outcome: 'an interrupted stream after a refusal was saved',
    data: {},
    message: '',
    unconfirmed: true,
    savedFailure: 'query_provider_admission_refused',
  },
])(
  'keeps confirmed history after a stream reports $outcome',
  async ({ data, message, unconfirmed, savedFailure }) => {
    const client = new QueryClient({
      defaultOptions: { queries: { retry: false, staleTime: Infinity } },
    })
    const listKey = queries.listQuerySessionsOptions({ path: { libraryId: 'library-1' } }).queryKey
    const sessionKey = queries.getQuerySessionOptions({ path: { sessionId } }).queryKey
    client.setQueryData(listKey, { items: [session], nextCursor: null, total: 1 })
    client.setQueryData(sessionKey, oldHistory)
    localStorage.setItem(
      'ironrag.v1.assistant.active-session:workspace-1:library-1',
      JSON.stringify(sessionId),
    )
    let stream!: ReadableStreamDefaultController<Uint8Array>
    const fetchMock = vi.fn().mockResolvedValue(
      new Response(
        new ReadableStream({
          start(controller) {
            stream = controller
          },
        }),
        { status: 200, headers: { 'x-ironrag-query-execution-id': executionId } },
      ),
    )
    const getExecution = vi
      .spyOn(queryApi, 'getExecution')
      .mockRejectedValue(new ApiError(503, { status: 503 }))
    vi.stubGlobal('fetch', fetchMock)
    const wrapper = ({ children }: { children: ReactNode }) => (
      <QueryClientProvider client={client}>{children}</QueryClientProvider>
    )
    const { result } = renderHook(
      () =>
        useAssistantSession({
          workspaceId: 'workspace-1',
          libraryId: 'library-1',
          t: ((key: string) => key) as TFunction,
        }),
      { wrapper },
    )
    await waitFor(() => expect(result.current.messages.map((m) => m.content)).toEqual(['Q', 'A1']))
    act(() => {
      expect(result.current.sendQuestion('Q')).toBe(true)
    })
    await waitFor(() => expect(fetchMock).toHaveBeenCalledTimes(1))
    await waitFor(() =>
      expect(result.current.messages.map((m) => m.content)).toEqual(['Q', 'A1', 'Q', '']),
    )

    // The history poll confirms the accepted turn and carries a newer message
    // written in another tab while this stream is still open.
    act(() => {
      client.setQueryData(sessionKey, {
        ...oldHistory,
        messages: [
          ...oldHistory.messages,
          { id: 'q2', role: 'user', content: 'Q', timestamp: '2026-05-13T00:00:03Z' },
          {
            id: executionId,
            role: 'assistant',
            content: savedFailure ?? '',
            executionId,
            ...(savedFailure ? {} : { elapsedMs: 100 }),
            timestamp: '2026-05-13T00:00:04Z',
          },
          { id: 'q-other', role: 'user', content: 'OTHER', timestamp: '2026-05-13T00:00:05Z' },
          {
            id: 'a-other',
            role: 'assistant',
            content: 'OTHER-A',
            executionId: 'other-execution',
            timestamp: '2026-05-13T00:00:06Z',
          },
        ],
      })
    })
    await waitFor(() =>
      expect(result.current.messages.map((m) => m.id)).toEqual([
        'q1',
        'a1',
        'q2',
        executionId,
        'q-other',
        'a-other',
      ]),
    )

    await act(async () => {
      stream.enqueue(new TextEncoder().encode(`data: ${JSON.stringify(data)}\n\n`))
      stream.close()
    })
    await waitFor(() => expect(result.current.isExecuting).toBe(false))
    await waitFor(() =>
      expect(result.current.messages.map((m) => [m.id, m.content])).toEqual([
        ['q1', 'Q'],
        ['a1', 'A1'],
        ['q2', 'Q'],
        [executionId, message],
        ['q-other', 'OTHER'],
        ['a-other', 'OTHER-A'],
      ]),
    )
    const failedReply = result.current.messages[3]
    expect(failedReply?.timestamp).toBe('2026-05-13T00:00:04Z')
    expect(failedReply?.elapsedMs).toBe(savedFailure ? undefined : 100)
    expect(failedReply?.executionId).toBe(executionId)
    expect(result.current.activeSession).toBe(sessionId)
    expect(fetchMock).toHaveBeenCalledTimes(1)
    if (savedFailure) {
      expect(failedReply?.failureCode).toBe(savedFailure)
      expect(failedReply?.outcomeUnconfirmed).toBeUndefined()
      expect(getExecution).toHaveBeenCalledExactlyOnceWith(executionId, expect.any(AbortSignal))
      return
    }
    if (unconfirmed) {
      expect(failedReply?.outcomeUnconfirmed).toBe(true)
      expect(getExecution).toHaveBeenCalledExactlyOnceWith(executionId, expect.any(AbortSignal))
      expect(result.current.retryMessageId).toBeNull()
      expect(result.current.retryQuestion(executionId)).toBe(false)

      act(() => {
        client.setQueryData<AssistantHydratedConversation>(sessionKey, (current) =>
          current
            ? {
                ...current,
                messages: current.messages.map((reply) =>
                  reply.id === executionId ? { ...reply, id: 'a2', content: 'A2' } : reply,
                ),
              }
            : current,
        )
      })
      await waitFor(() =>
        expect(result.current.messages[3]).toMatchObject({ id: 'a2', content: 'A2' }),
      )
      expect(result.current.messages[3]?.outcomeUnconfirmed).toBeUndefined()
      expect(result.current.retryMessageId).toBeNull()
      return
    }

    expect(getExecution).not.toHaveBeenCalled()
    expect(result.current.retryMessageId).toBe(executionId)
    expect(result.current.retryQuestion('a-other')).toBe(false)
  },
)

it('uses the server conversation for a first turn and keeps a turn failure there', async () => {
  apiClient.setConfig({ baseUrl: 'http://localhost' })
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false, staleTime: Infinity } },
  })
  const listKey = queries.listQuerySessionsOptions({ path: { libraryId: 'library-1' } }).queryKey
  const sessionKey = queries.getQuerySessionOptions({ path: { sessionId } }).queryKey
  client.setQueryData(listKey, { items: [], nextCursor: null, total: 0 })
  client.setQueryData(sessionKey, { session, messages: [] } satisfies AssistantHydratedConversation)
  vi.stubGlobal(
    'fetch',
    vi.fn(async () => Response.json({ items: [session], nextCursor: null, total: 1 })),
  )
  const create = vi.spyOn(queryApi, 'createSession').mockResolvedValue(session)
  const send = vi
    .spyOn(queryApi, 'createTurnStream')
    .mockRejectedValue(new ApiError(503, { status: 503 }))
  const onSessionCreateFailure = vi.fn()
  const wrapper = ({ children }: { children: ReactNode }) => (
    <QueryClientProvider client={client}>{children}</QueryClientProvider>
  )
  const { result } = renderHook(
    () =>
      useAssistantSession({
        workspaceId: session.workspaceId,
        libraryId: session.libraryId,
        t: ((key: string) => key) as TFunction,
      }),
    { wrapper },
  )

  act(() => {
    expect(result.current.sendQuestion('First question', { onSessionCreateFailure })).toBe(true)
  })
  await waitFor(() => {
    expect(result.current.activeSession).toBe(sessionId)
    expect(result.current.messages.map((message) => message.content)).toEqual([
      'First question',
      'assistant.temporarilyUnavailable',
    ])
    expect(result.current.retryMessageId).toBe(result.current.messages.at(-1)?.id)
  })
  expect(create).toHaveBeenCalledExactlyOnceWith(session.workspaceId, session.libraryId)
  expect(send).toHaveBeenCalledExactlyOnceWith(
    sessionId,
    'First question',
    expect.any(Function),
    expect.any(Function),
  )
  expect(onSessionCreateFailure).not.toHaveBeenCalled()
})

it('returns to a usable empty transcript when History loses the selected conversation', async () => {
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false, staleTime: Infinity } },
  })
  const listKey = queries.listQuerySessionsOptions({ path: { libraryId: 'library-1' } }).queryKey
  const sessionKey = queries.getQuerySessionOptions({ path: { sessionId } }).queryKey
  const storageKey = 'ironrag.v1.assistant.active-session:workspace-1:library-1'
  client.setQueryData(listKey, { items: [session], nextCursor: null, total: 1 })
  client.setQueryData(sessionKey, oldHistory)
  localStorage.setItem(storageKey, JSON.stringify(sessionId))

  const wrapper = ({ children }: { children: ReactNode }) => (
    <QueryClientProvider client={client}>{children}</QueryClientProvider>
  )
  const { result } = renderHook(
    () =>
      useAssistantSession({
        workspaceId: session.workspaceId,
        libraryId: session.libraryId,
        t: ((key: string) => key) as TFunction,
      }),
    { wrapper },
  )
  await waitFor(() => expect(result.current.messages.at(-1)?.content).toBe('A1'))

  act(() => {
    client.setQueryData(listKey, { items: [], nextCursor: null, total: 0 })
  })
  await waitFor(() => {
    expect(result.current.activeSession).toBeNull()
    expect(result.current.messages).toEqual([])
    expect(result.current.canSend).toBe(true)
  })
  expect(localStorage.getItem(storageKey)).toBeNull()
})

it('never renders the previous conversation or its retry while a selected one loads', async () => {
  apiClient.setConfig({ baseUrl: 'http://localhost' })
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false, staleTime: Infinity } },
  })
  const other = { ...session, id: 'session-2', title: 'B' }
  const listKey = queries.listQuerySessionsOptions({ path: { libraryId: 'library-1' } }).queryKey
  const detailsKey = (id: string) =>
    queries.getQuerySessionOptions({ path: { sessionId: id } }).queryKey
  client.setQueryData(listKey, { items: [session, other], nextCursor: null, total: 2 })
  client.setQueryData(detailsKey(sessionId), oldHistory)
  localStorage.setItem(
    'ironrag.v1.assistant.active-session:workspace-1:library-1',
    JSON.stringify(sessionId),
  )
  const send = vi
    .spyOn(queryApi, 'createTurnStream')
    .mockRejectedValue(new ApiError(503, { status: 503 }))
  let finishOther!: (response: Response) => void
  const readOther = vi.fn(
    () =>
      new Promise<Response>((resolve) => {
        finishOther = resolve
      }),
  )
  vi.stubGlobal(
    'fetch',
    vi.fn((input: Request | string) => {
      const url = typeof input === 'string' ? input : input.url
      if (url.endsWith(`/v1/query/sessions/${other.id}`)) return readOther()
      return Promise.resolve(Response.json({ items: [session, other], nextCursor: null, total: 2 }))
    }),
  )
  const wrapper = ({ children }: { children: ReactNode }) => (
    <QueryClientProvider client={client}>{children}</QueryClientProvider>
  )
  const { result } = renderHook(
    () =>
      useAssistantSession({
        workspaceId: 'workspace-1',
        libraryId: 'library-1',
        t: ((key: string) => key) as TFunction,
      }),
    { wrapper },
  )
  await waitFor(() => expect(result.current.messages.at(-1)?.content).toBe('A1'))
  act(() => {
    expect(result.current.sendQuestion('Only for conversation A')).toBe(true)
  })
  await waitFor(() => {
    expect(result.current.isExecuting).toBe(false)
    expect(result.current.messages.at(-1)?.content).toBe('assistant.temporarilyUnavailable')
  })
  const retryMessage = result.current.retryMessageId
  if (retryMessage === null) throw new Error('expected a retry for A')
  const staleRetry = result.current.retryQuestion
  act(() => {
    result.current.selectSession(other.id)
    expect(staleRetry(retryMessage)).toBe(false)
  })
  expect(result.current.activeSession).toBe(other.id)
  expect(result.current.sessionLoading).toBe(true)
  expect(result.current.messages).toEqual([])
  expect(result.current.retryMessageId).toBeNull()
  await waitFor(() => expect(readOther).toHaveBeenCalledTimes(1))

  const content = 'A different saved answer in B.'
  await act(async () => {
    finishOther(
      Response.json({
        session: other,
        messages: [
          {
            id: 'answer-b',
            role: 'assistant',
            content,
            timestamp: other.updatedAt,
            executionId: 'execution-b',
          },
        ],
      }),
    )
  })
  await waitFor(() => expect(result.current.messages.map((m) => m.content)).toEqual([content]))
  expect(result.current.retryMessageId).toBeNull()
  expect(staleRetry(retryMessage)).toBe(false)
  const selectedQuery = client.getQueryCache().find({ queryKey: detailsKey(other.id) })
  if (!selectedQuery) throw new Error('expected an observed query for B')
  act(() => {
    selectedQuery.setState({
      data: undefined,
      error: new ApiError(403, { status: 403 }),
      status: 'error',
    })
  })
  await waitFor(() => expect(result.current.messages).toEqual([]))
  expect(result.current.sessionLoadError).toBe(true)
  expect(result.current.sendQuestion('A question after access was revoked')).toBe(false)
  expect(send).toHaveBeenCalledTimes(1)
})
