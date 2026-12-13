import {
  QueryClient,
  type QueryFunction,
  type QueryKey,
  type SkipToken,
} from '@tanstack/react-query'
import type { ApiErrorBody } from './generated'
import type { CreateClientConfig, client as GeneratedClient } from './generated/client.gen'

const responseStatuses = new WeakMap<object, number>()

export function installQueryErrorStatusInterceptor(client: typeof GeneratedClient): void {
  client.interceptors.error.use((error, response) => {
    if (response && error !== null && typeof error === 'object') {
      responseStatuses.set(error, response.status)
    }
    if (
      response &&
      (response.status === 401 || response.status === 403) &&
      (error === null || typeof error !== 'object')
    ) {
      return new ApiError(response.status, toApiErrorBody(error, response.status))
    }
    return error
  })
}

export function isDeniedQueryError(error: unknown): boolean {
  if (error instanceof ApiError) return error.status === 401 || error.status === 403
  if (error === null || typeof error !== 'object') return false
  const status =
    responseStatuses.get(error) ??
    ('status' in error &&
    'type' in error &&
    typeof error.type === 'string' &&
    'title' in error &&
    typeof error.title === 'string' &&
    'code' in error &&
    typeof error.code === 'string'
      ? error.status
      : undefined)
  return status === 401 || status === 403
}

export function createAppQueryClient(): QueryClient {
  const fetchGenerations = new WeakMap<object, object>()
  return new QueryClient({
    defaultOptions: {
      queries: {
        staleTime: 30_000,
        retry: retryContractViolation,
        refetchOnWindowFocus: false,
        networkMode: 'online',
        // The native fetch boundary is used only to discard denied data before
        // observer notification; it never persists a response.
        persister: async (queryFn, context, query) => {
          const generation = {}
          fetchGenerations.set(query, generation)
          try {
            return await queryFn(context)
          } catch (error) {
            if (
              isDeniedQueryError(error) &&
              fetchGenerations.get(query) === generation &&
              query.state.fetchStatus === 'fetching' &&
              context.client.getQueryCache().get(query.queryHash) === query
            ) {
              query.setState({ data: undefined, dataUpdatedAt: 0 })
            }
            throw error
          }
        },
      },
      // Form submissions must settle now, not replay when connectivity returns.
      mutations: { networkMode: 'always', retry: 0 },
    },
  })
}

export const createClientConfig: CreateClientConfig = (config) => ({
  ...config,
  baseUrl: '',
  credentials: 'include',
})

/**
 * A response that violates the wire contract its endpoint owns. Retrying cannot
 * repair a deterministic malformed body, so it settles the query at once and
 * keeps the raw response out of the cache.
 */
export class ResponseContractError extends Error {
  constructor(message: string) {
    super(message)
    this.name = 'ResponseContractError'
  }
}

/**
 * Reject malformed responses in the request lifecycle, before they enter the
 * cache. A failure inside an endpoint-owned validator becomes a
 * {@link ResponseContractError} unless the validator already raised one, so a
 * caller can still distinguish its own typed contract error.
 */
export function validateQueryResponse<TData, TKey extends QueryKey>(
  queryFn: QueryFunction<TData, TKey> | SkipToken | undefined,
  validate: (data: TData) => unknown,
): QueryFunction<TData, TKey> {
  return async (context) => {
    if (typeof queryFn !== 'function') throw new TypeError('Query request function is missing')
    const data = await queryFn(context)
    try {
      validate(data)
    } catch (error) {
      if (error instanceof ResponseContractError) throw error
      throw new ResponseContractError(error instanceof Error ? error.message : String(error))
    }
    return data
  }
}

/**
 * One retry is for a transient transport failure. A contract violation is
 * deterministic: retrying only delays the operator-visible error and leaves the
 * query in a cancellable retry window where a later refetch can restart it.
 */
export function retryContractViolation(failureCount: number, error: unknown): boolean {
  if (error instanceof ResponseContractError || isDeniedQueryError(error)) return false
  return failureCount < 1
}

export async function readApiErrorBody(response: Response): Promise<Partial<ApiErrorBody>> {
  const status = response.status
  const text = await response.text().catch(() => '')
  if (!text) return { status }

  let parsed: unknown
  try {
    parsed = JSON.parse(text)
  } catch {
    if (response.headers.get('content-type')?.startsWith('text/plain')) {
      return { detail: text, status }
    }
    return { status }
  }
  if (typeof parsed !== 'object' || parsed === null || Array.isArray(parsed)) return { status }
  return toApiErrorBody(parsed, status)
}

function toApiErrorBody(error: unknown, status: number): Partial<ApiErrorBody> {
  if (error instanceof Error) {
    return { detail: error.message, status }
  }
  if (error === null || Array.isArray(error) || typeof error !== 'object') {
    return { detail: String(error), status }
  }

  const body: Record<string, unknown> = { ...error, status }
  for (const key of ['code', 'detail', 'title', 'type']) {
    if (typeof body[key] !== 'string') delete body[key]
  }
  if (body.request_id !== null && typeof body.request_id !== 'string') delete body.request_id
  return body
}

export class ApiError extends Error {
  public readonly code: string | undefined

  constructor(
    public status: number,
    public body: Partial<ApiErrorBody>,
  ) {
    super(body.detail || body.title || `API error ${status}`)
    this.name = 'ApiError'
    this.code = body.code
  }
}

export type ApiProblem = Readonly<{
  body: Partial<ApiErrorBody>
  code: string | undefined
  status: number
}>

export function getApiProblem(error: unknown): ApiProblem | null {
  return error instanceof ApiError
    ? { body: error.body, code: error.code, status: error.status }
    : null
}

/**
 * Convert a generated-client result envelope into the thrown ApiError used by
 * imperative API facades.
 */
export function unwrap<T>(result: {
  data?: T | undefined
  error?: unknown
  response?: Response | undefined
}): T {
  if (result.error !== undefined && result.error !== null) {
    const status = result.response?.status ?? 0
    throw new ApiError(status, toApiErrorBody(result.error, status))
  }
  if (result.data === undefined) {
    return undefined as T
  }
  return result.data
}
