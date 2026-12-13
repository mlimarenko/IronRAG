import { onlineManager, QueryClient, QueryObserver } from '@tanstack/react-query'
import { describe, expect, it, vi } from 'vitest'

import {
  ApiError,
  createAppQueryClient,
  installQueryErrorStatusInterceptor,
  isDeniedQueryError,
  ResponseContractError,
  getApiProblem,
  readApiErrorBody,
  retryContractViolation,
  unwrap,
  validateQueryResponse,
} from './runtime'
import { createClient, createConfig } from './generated/client'
import { listIngestQueueQueryKey } from './generated/@tanstack/react-query.gen'

describe('generated query keys', () => {
  it('distinguishes an explicit same-origin base URL from the client default', () => {
    const client = createClient(createConfig({ baseUrl: 'https://example.test' }))

    expect(listIngestQueueQueryKey({ client })[0].baseUrl).toBe('https://example.test')
    expect(listIngestQueueQueryKey({ client, baseUrl: '' })[0].baseUrl).toBe('')
  })
})

describe('validated query responses', () => {
  it('keeps malformed data out of the cache and recovers with the original wire value', async () => {
    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } })
    const queryKey = ['validated-response'] as const
    const valid = { items: ['entry'] }
    const request = vi.fn().mockResolvedValueOnce({ items: null }).mockResolvedValueOnce(valid)
    const validate = vi.fn((data: { items: unknown }) => {
      if (!Array.isArray(data.items)) throw new TypeError('items must be an array')
    })
    const options = { queryKey, queryFn: validateQueryResponse(request, validate) }

    const failure = await client.fetchQuery(options).catch((error: unknown) => error)
    expect(failure).toBeInstanceOf(ResponseContractError)
    expect(failure).toMatchObject({ message: 'items must be an array' })
    expect(client.getQueryData(queryKey)).toBeUndefined()
    expect(client.getQueryState(queryKey)?.status).toBe('error')

    await expect(client.fetchQuery(options)).resolves.toBe(valid)
    expect(client.getQueryData(queryKey)).toBe(valid)
    expect(request).toHaveBeenCalledTimes(2)
    expect(validate).toHaveBeenCalledTimes(2)
    client.clear()
  })

  it('retries a transport failure once but never a contract violation', () => {
    const contractError = new ResponseContractError('items must be an array')
    expect(retryContractViolation(0, contractError)).toBe(false)
    expect(retryContractViolation(0, new Error('Failed to fetch'))).toBe(true)
    expect(retryContractViolation(1, new Error('Failed to fetch'))).toBe(false)
  })

  it('keeps a typed endpoint contract error instead of wrapping it again', async () => {
    const typed = new ResponseContractError('queue contract')
    const options = {
      queryKey: ['typed-contract-error'] as const,
      queryFn: validateQueryResponse(vi.fn().mockResolvedValue({ items: [] }), () => {
        throw typed
      }),
    }
    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } })

    await expect(client.fetchQuery(options)).rejects.toBe(typed)
    client.clear()
  })
})

describe('query denial', () => {
  it('discards a local cache write made during the currently denied fetch', async () => {
    const client = createAppQueryClient()
    const queryKey = ['local-update'] as const
    client.setQueryData(queryKey, 'warm')
    let deny!: (error: unknown) => void
    const observer = new QueryObserver(client, {
      queryKey,
      queryFn: () =>
        new Promise<string>((_, reject) => {
          deny = reject
        }),
    })
    const notifications: Array<{ status: string; data: unknown }> = []
    const unsubscribe = observer.subscribe((result) => {
      notifications.push({ status: result.status, data: result.data })
    })
    const pending = observer.refetch()
    client.setQueryData(queryKey, 'local update')
    deny(new ApiError(403, { status: 403 }))
    await pending
    expect(client.getQueryData(queryKey)).toBeUndefined()
    expect(observer.getCurrentResult().data).toBeUndefined()
    expect(notifications.filter((result) => result.status === 'error')).toEqual([
      { status: 'error', data: undefined },
    ])
    unsubscribe()
    client.clear()
  })

  it('never notifies an observer of a denial with warm data', async () => {
    const client = createAppQueryClient()
    const queryKey = ['observed'] as const
    client.setQueryData(queryKey, 'secret')
    const observer = new QueryObserver(client, {
      queryKey,
      queryFn: async () => {
        throw new ApiError(403, { status: 403 })
      },
    })
    const notifications: Array<{ status: string; data: unknown }> = []
    const unsubscribe = observer.subscribe((result) => {
      notifications.push({ status: result.status, data: result.data })
    })
    await observer.refetch()
    expect(notifications.filter((result) => result.status === 'error')).toEqual([
      { status: 'error', data: undefined },
    ])
    unsubscribe()
    client.clear()
  })

  it.each([401, 403])('classifies a non-JSON HTTP %i denial', async (status) => {
    for (const body of ['', 'denied']) {
      const client = createClient(
        createConfig({
          baseUrl: 'https://example.test',
          fetch: async () => new Response(body, { status }),
        }),
      )
      installQueryErrorStatusInterceptor(client)
      const error = await client
        .get({ url: '/test', throwOnError: true })
        .catch((value: unknown) => value)
      expect(error).toBeInstanceOf(ApiError)
      expect(isDeniedQueryError(error)).toBe(true)
    }
  })

  it('discards a warm generated read on a plain-text HTTP denial without retry', async () => {
    const fetch = vi.fn(async () => new Response('denied', { status: 403 }))
    const transport = createClient(createConfig({ baseUrl: 'https://example.test', fetch }))
    installQueryErrorStatusInterceptor(transport)
    const client = createAppQueryClient()
    const queryKey = ['generated-denial'] as const
    client.setQueryData(queryKey, 'secret')
    const observer = new QueryObserver(client, {
      queryKey,
      queryFn: () => transport.get({ url: '/test', throwOnError: true }),
    })
    const errors: unknown[] = []
    const unsubscribe = observer.subscribe((result) => {
      if (result.isError) errors.push(result.data)
    })
    await observer.refetch()
    expect(fetch).toHaveBeenCalledTimes(1)
    expect(errors).toEqual([undefined])
    expect(client.getQueryData(queryKey)).toBeUndefined()
    unsubscribe()
    client.clear()
  })

  it('does not erase a newer success after an old cancelled request denies', async () => {
    const client = createAppQueryClient()
    const queryKey = ['race'] as const
    client.setQueryData(queryKey, 'old')
    let rejectOld!: (error: unknown) => void
    let resolveNew!: (value: string) => void
    const request = vi
      .fn()
      .mockImplementationOnce(
        () =>
          new Promise<string>((_, reject) => {
            rejectOld = reject
          }),
      )
      .mockImplementationOnce(
        () =>
          new Promise<string>((resolve) => {
            resolveNew = resolve
          }),
      )
    const observer = new QueryObserver(client, { queryKey, queryFn: request })
    const unsubscribe = observer.subscribe(() => {})
    const first = observer.refetch()
    const second = observer.refetch()
    resolveNew('new')
    await second
    rejectOld(new ApiError(403, { status: 403 }))
    await first
    await Promise.resolve()
    expect(client.getQueryData(queryKey)).toBe('new')
    unsubscribe()
    client.clear()
  })

  it('does not erase warm data when a cancelled fetch denies while its replacement is running', async () => {
    const client = createAppQueryClient()
    const queryKey = ['in-flight-race'] as const
    client.setQueryData(queryKey, 'warm')
    let rejectOld!: (error: unknown) => void
    let resolveNew!: (value: string) => void
    const request = vi
      .fn()
      .mockImplementationOnce(
        () =>
          new Promise<string>((_, reject) => {
            rejectOld = reject
          }),
      )
      .mockImplementationOnce(
        () =>
          new Promise<string>((resolve) => {
            resolveNew = resolve
          }),
      )
    const observer = new QueryObserver(client, { queryKey, queryFn: request })
    const unsubscribe = observer.subscribe(() => {})
    const first = observer.refetch()
    const second = observer.refetch()
    rejectOld(new ApiError(403, { status: 403 }))
    await Promise.resolve()
    await Promise.resolve()
    expect(client.getQueryData(queryKey)).toBe('warm')
    resolveNew('new')
    await second
    await first
    unsubscribe()
    client.clear()
  })

  it('keeps the default online-only fetch behavior', async () => {
    const client = createAppQueryClient()
    client.mount()
    onlineManager.setOnline(false)
    try {
      const request = vi.fn().mockResolvedValue('available')
      const pending = client.fetchQuery({ queryKey: ['offline'], queryFn: request })
      expect(client.getQueryState(['offline'])?.fetchStatus).toBe('paused')
      expect(request).not.toHaveBeenCalled()
      onlineManager.setOnline(true)
      await expect(pending).resolves.toBe('available')
    } finally {
      onlineManager.setOnline(true)
      client.unmount()
      client.clear()
    }
  })
  it('uses the HTTP status without changing the generated problem body', async () => {
    const client = createClient(
      createConfig({
        baseUrl: 'https://example.test',
        fetch: async () => Response.json({ status: 403, code: 'forbidden' }, { status: 503 }),
      }),
    )
    installQueryErrorStatusInterceptor(client)
    const result = await client.get({ url: '/test' })
    expect(result.error).toEqual({ status: 403, code: 'forbidden' })
    expect(isDeniedQueryError(result.error)).toBe(false)
    expect(isDeniedQueryError(new ApiError(403, { status: 403 }))).toBe(true)
  })

  it('retains warm data and retries a transient failure once', async () => {
    const client = createAppQueryClient()
    const queryKey = ['transient'] as const
    client.setQueryData(queryKey, 'visible')
    const request = vi.fn().mockRejectedValue(new Error('offline'))
    await expect(
      client.fetchQuery({ queryKey, queryFn: request, staleTime: 0, retryDelay: 0 }),
    ).rejects.toThrow('offline')
    expect(request).toHaveBeenCalledTimes(2)
    expect(client.getQueryData(queryKey)).toBe('visible')
    client.clear()
  })
})

describe('readApiErrorBody', () => {
  it('keeps problem extensions and uses the HTTP status', async () => {
    const problem = {
      code: 'duplicate_content',
      title: 'Duplicate Content',
      detail: 'Document already exists',
      type: 'https://example.test/problems/duplicate-content',
      request_id: 'request-1',
      existingDocumentId: 'document-1',
    }
    const response = Response.json({ ...problem, status: 400 }, { status: 409 })
    await expect(readApiErrorBody(response)).resolves.toEqual({ ...problem, status: 409 })
  })

  it('discards invalid problem fields without dropping extensions', async () => {
    const response = Response.json(
      { code: 123, detail: {}, title: [], type: false, request_id: 1, remaining: 0 },
      { status: 503 },
    )
    await expect(readApiErrorBody(response)).resolves.toEqual({ status: 503, remaining: 0 })
  })
})

describe('unwrap', () => {
  it('preserves an Error message from a generated-client failure', () => {
    expect(() => unwrap({ error: new Error('transport unavailable') })).toThrow(
      'transport unavailable',
    )
  })

  it('preserves the complete generated-client problem document', () => {
    try {
      unwrap({
        error: {
          detail: 'request rejected',
          code: 'invalid_request',
          title: 'Bad Request',
          type: 'https://example.test/problems/invalid-request',
          request_id: 'request-1',
          existingDocumentId: 'document-1',
          status: 400,
        },
        response: new Response(null, { status: 400 }),
      })
      throw new Error('expected unwrap to throw')
    } catch (error) {
      expect(error).toBeInstanceOf(ApiError)
      expect((error as ApiError).status).toBe(400)
      expect((error as ApiError).body).toEqual({
        detail: 'request rejected',
        code: 'invalid_request',
        title: 'Bad Request',
        type: 'https://example.test/problems/invalid-request',
        request_id: 'request-1',
        existingDocumentId: 'document-1',
        status: 400,
      })
      expect((error as ApiError).code).toBe('invalid_request')
      expect(getApiProblem(error)).toMatchObject({
        status: 400,
        code: 'invalid_request',
        body: { existingDocumentId: 'document-1' },
      })
    }
  })

  it('does not use legacy error or message fields', () => {
    try {
      unwrap({
        error: { error: 'legacy error', message: 'legacy message' },
        response: new Response(null, { status: 400 }),
      })
      throw new Error('expected unwrap to throw')
    } catch (error) {
      expect(error).toBeInstanceOf(ApiError)
      expect((error as ApiError).message).toBe('API error 400')
      expect((error as ApiError).body).toEqual({
        error: 'legacy error',
        message: 'legacy message',
        status: 400,
      })
    }
  })
})
