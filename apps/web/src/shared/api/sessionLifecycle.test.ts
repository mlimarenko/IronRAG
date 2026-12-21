import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import { authApi, type SessionResolveResponse } from './auth'
import { documentsApi } from './documents'
import { Iam } from './generated'
import { client } from './generated/client.gen'
import { iamSessionResolve } from './mocks/fixtures'
import { isDeniedQueryError } from './runtime'
import {
  IDENTITY_CONFIRMATION_TIMEOUT_MS,
  currentSessionEpoch,
  installBrowserApiInterceptors,
  markSessionSignedOut,
  reportUnauthorizedResponse,
  subscribeToSessionExpired,
  syncSessionIdentity,
} from './sessionLifecycle'

function deferred<T>() {
  let resolve!: (value: T) => void
  const promise = new Promise<T>((settle) => {
    resolve = settle
  })
  return { promise, resolve }
}

function guestSession(): SessionResolveResponse {
  return {
    mode: 'guest',
    locale: 'en',
    session: null,
    me: null,
    shellBootstrap: null,
    bootstrapStatus: { setupRequired: false, ssoAvailable: false, telemetryEnabled: true },
    message: null,
  }
}

/// The signed-in fixture answered as another principal — the identity the
/// browser holds now, while the app still shows the one it started with.
function sessionOfOtherPrincipal(principalId: string): SessionResolveResponse {
  const session = iamSessionResolve()
  const { me, shellBootstrap } = session
  if (!me || !shellBootstrap?.viewer) throw new Error('session fixture must name a principal')
  return {
    ...session,
    me: { ...me, principal: { ...me.principal, id: principalId } },
    shellBootstrap: { ...shellBootstrap, viewer: { ...shellBootstrap.viewer, principalId } },
  }
}

describe('session lifecycle', () => {
  let unsubscribe: (() => void) | null = null

  beforeEach(() => {
    markSessionSignedOut()
    unsubscribe = null
    vi.spyOn(authApi, 'resolveSession')
  })

  afterEach(() => {
    unsubscribe?.()
    markSessionSignedOut()
    vi.restoreAllMocks()
    vi.unstubAllGlobals()
    vi.useRealTimers()
    client.interceptors.error.clear()
    client.interceptors.request.clear()
  })

  function watchExpiry() {
    const listener = vi.fn()
    unsubscribe = subscribeToSessionExpired(listener)
    return listener
  }

  async function settle() {
    // The identity confirmation is a request; let its promise chain run out.
    await new Promise((resolve) => setTimeout(resolve, 0))
  }

  it.each([false, true])(
    'reports generated 401 only for its issuing epoch (stale=%s)',
    async (stale) => {
      installBrowserApiInterceptors()
      const listener = watchExpiry()
      syncSessionIdentity('principal-1')
      const gate = deferred<Response>()
      const started = deferred<void>()
      const request = Iam.getIamContext({
        baseUrl: 'http://api.test',
        fetch: () => {
          started.resolve()
          return gate.promise
        },
      })
      await started.promise
      if (stale) syncSessionIdentity('principal-2')
      vi.mocked(authApi.resolveSession).mockResolvedValue(
        stale ? guestSession() : iamSessionResolve(),
      )
      gate.resolve(Response.json({ status: 401, code: 'unauthorized' }, { status: 401 }))
      const result = await request
      await settle()
      expect(result.response?.status).toBe(401)
      expect(result.error).toEqual({ status: 401, code: 'unauthorized' })
      expect(authApi.resolveSession).toHaveBeenCalledTimes(stale ? 0 : 1)
      expect(listener).not.toHaveBeenCalled()
    },
  )

  it.each([false, true])(
    'reports direct 401 only for its issuing epoch (stale=%s)',
    async (stale) => {
      const listener = watchExpiry()
      syncSessionIdentity('principal-1')
      const gate = deferred<Response>()
      const fetchMock = vi.fn(() => gate.promise)
      vi.stubGlobal('fetch', fetchMock)
      const request = documentsApi.getEditorSourceText('document')
      if (stale) syncSessionIdentity('principal-2')
      vi.mocked(authApi.resolveSession).mockResolvedValue(
        stale ? guestSession() : iamSessionResolve(),
      )
      gate.resolve(Response.json({ detail: 'denied' }, { status: 401 }))
      await expect(request).rejects.toMatchObject({ status: 401, body: { detail: 'denied' } })
      await settle()
      expect(fetchMock).toHaveBeenCalledOnce()
      expect(authApi.resolveSession).toHaveBeenCalledTimes(stale ? 0 : 1)
      expect(listener).not.toHaveBeenCalled()
    },
  )

  it('keeps a signed-in reader when the identity endpoint still names them', async () => {
    // The reported defect: an optional workspace cost summary answered 401 for
    // a reader whose own session was alive, and the screen sent them to
    // /login. The denied operation stays a failed request; the session does
    // not end.
    const listener = watchExpiry()
    syncSessionIdentity('principal-1')
    vi.mocked(authApi.resolveSession).mockResolvedValue(iamSessionResolve())

    reportUnauthorizedResponse(401, currentSessionEpoch())
    await settle()

    expect(authApi.resolveSession).toHaveBeenCalledOnce()
    expect(listener).not.toHaveBeenCalled()
  })

  it('ends the session when the identity endpoint names nobody', async () => {
    const listener = watchExpiry()
    syncSessionIdentity('principal-1')
    vi.mocked(authApi.resolveSession).mockResolvedValue(guestSession())

    reportUnauthorizedResponse(401, currentSessionEpoch())
    await settle()

    expect(listener).toHaveBeenCalledTimes(1)
  })

  it('ends the session when the browser now holds another principal', async () => {
    const listener = watchExpiry()
    syncSessionIdentity('principal-1')
    vi.mocked(authApi.resolveSession).mockResolvedValue(sessionOfOtherPrincipal('principal-2'))

    reportUnauthorizedResponse(401, currentSessionEpoch())
    await settle()

    expect(listener).toHaveBeenCalledTimes(1)
  })

  it('does not keep the session on an answer that is not authenticated', async () => {
    // The answer names the right principal but is not a signed-in session —
    // setup mode, a guest answer with a principal in it, anything short of
    // `authenticated` proves nothing.
    const listener = watchExpiry()
    syncSessionIdentity('principal-1')
    vi.mocked(authApi.resolveSession).mockResolvedValue({
      ...iamSessionResolve(),
      mode: 'bootstrap_required',
    })

    reportUnauthorizedResponse(401, currentSessionEpoch())
    await settle()

    expect(listener).toHaveBeenCalledTimes(1)
  })

  it('does not keep the session on an answer that names two principals', async () => {
    // The shell viewer and `me` are the same identity written twice. When they
    // disagree, neither copy is evidence of who this browser is.
    const listener = watchExpiry()
    syncSessionIdentity('principal-1')
    const session = iamSessionResolve()
    const { me } = session
    if (!me) throw new Error('session fixture must name a principal')
    vi.mocked(authApi.resolveSession).mockResolvedValue({
      ...session,
      me: { ...me, principal: { ...me.principal, id: 'principal-2' } },
    })

    reportUnauthorizedResponse(401, currentSessionEpoch())
    await settle()

    expect(listener).toHaveBeenCalledTimes(1)
  })

  it('fails closed when the identity answer cannot be read', async () => {
    const listener = watchExpiry()
    syncSessionIdentity('principal-1')
    const unreadable = {
      ...iamSessionResolve(),
      me: { principal: null },
    } as unknown as SessionResolveResponse
    vi.mocked(authApi.resolveSession).mockResolvedValue(unreadable)

    reportUnauthorizedResponse(401, currentSessionEpoch())
    await settle()

    expect(listener).toHaveBeenCalledTimes(1)
  })

  it('does not confirm a session from the shell label without its authenticated principal', async () => {
    const listener = watchExpiry()
    syncSessionIdentity('principal-1')
    vi.mocked(authApi.resolveSession).mockResolvedValue({ ...iamSessionResolve(), me: null })

    reportUnauthorizedResponse(401, currentSessionEpoch())
    await settle()

    expect(listener).toHaveBeenCalledOnce()
  })

  it('fails closed when the identity read misses its deadline', async () => {
    // A stalled read must not leave the guard armed forever: the check carries
    // its own deadline and aborts that one request.
    vi.useFakeTimers()
    const listener = watchExpiry()
    syncSessionIdentity('principal-1')
    const signals: Array<AbortSignal | undefined> = []
    vi.mocked(authApi.resolveSession).mockImplementation(
      (_selection, options) =>
        new Promise((_resolve, reject) => {
          signals.push(options?.signal)
          options?.signal?.addEventListener('abort', () => {
            reject(new DOMException('The operation was aborted.', 'AbortError'))
          })
        }),
    )

    reportUnauthorizedResponse(401, currentSessionEpoch())
    await vi.advanceTimersByTimeAsync(IDENTITY_CONFIRMATION_TIMEOUT_MS)

    expect(signals).toHaveLength(1)
    expect(signals[0]?.aborted).toBe(true)
    expect(listener).toHaveBeenCalledTimes(1)
  })

  it('fails closed when the identity cannot be established', async () => {
    const listener = watchExpiry()
    syncSessionIdentity('principal-1')
    vi.mocked(authApi.resolveSession).mockRejectedValue(new Error('network down'))

    reportUnauthorizedResponse(401, currentSessionEpoch())
    await settle()

    expect(listener).toHaveBeenCalledTimes(1)
  })

  it('asks the identity endpoint once for a burst of parallel 401s', async () => {
    // The screen a session dies on has several requests in flight. Each one
    // gets its own 401; one confirmation answers all of them, and the user must
    // not get one banner per request.
    const listener = watchExpiry()
    syncSessionIdentity('principal-1')
    vi.mocked(authApi.resolveSession).mockResolvedValue(guestSession())

    for (let index = 0; index < 8; index += 1)
      reportUnauthorizedResponse(401, currentSessionEpoch())
    await settle()

    expect(authApi.resolveSession).toHaveBeenCalledOnce()
    expect(listener).toHaveBeenCalledTimes(1)
  })

  it('does not let a confirmation that outlived a sign-out expire the session', async () => {
    // The reader signed out while the check was in flight; its answer belongs
    // to a session that no longer exists.
    const listener = watchExpiry()
    syncSessionIdentity('principal-1')
    vi.mocked(authApi.resolveSession).mockResolvedValue(guestSession())

    reportUnauthorizedResponse(401, currentSessionEpoch())
    markSessionSignedOut()
    await settle()

    expect(listener).not.toHaveBeenCalled()
  })

  it('does not let a confirmation that outlived a sign-in expire the new session', async () => {
    // A new identity armed the shell while the previous session's check was
    // still running. Expiring here would sign the new reader out for the old
    // one's 401, and the stale check must not swallow the new session's own.
    const listener = watchExpiry()
    syncSessionIdentity('principal-1')
    vi.mocked(authApi.resolveSession).mockResolvedValueOnce(guestSession())

    reportUnauthorizedResponse(401, currentSessionEpoch())
    syncSessionIdentity('principal-2')
    vi.mocked(authApi.resolveSession).mockResolvedValue(sessionOfOtherPrincipal('principal-2'))
    reportUnauthorizedResponse(401, currentSessionEpoch())
    await settle()

    expect(authApi.resolveSession).toHaveBeenCalledTimes(2)
    expect(listener).not.toHaveBeenCalled()
  })

  it('checks again on a later 401 once the identity was confirmed', async () => {
    // A confirmed check must release the guard; otherwise the next burst would
    // be ignored for the rest of the session.
    const listener = watchExpiry()
    syncSessionIdentity('principal-1')
    vi.mocked(authApi.resolveSession).mockResolvedValue(iamSessionResolve())

    reportUnauthorizedResponse(401, currentSessionEpoch())
    await settle()
    reportUnauthorizedResponse(401, currentSessionEpoch())
    await settle()

    expect(authApi.resolveSession).toHaveBeenCalledTimes(2)
    expect(listener).not.toHaveBeenCalled()
  })

  it('keeps a running check through a same-principal re-arm', async () => {
    // The shell re-applied the same person's session (a scope refresh). That is
    // not a new session: the check already in flight still decides this one.
    const listener = watchExpiry()
    syncSessionIdentity('principal-1')
    const read = deferred<SessionResolveResponse>()
    vi.mocked(authApi.resolveSession).mockReturnValueOnce(read.promise)

    reportUnauthorizedResponse(401, currentSessionEpoch())
    syncSessionIdentity('principal-1')
    // A second 401 while the check runs shares it rather than starting another.
    reportUnauthorizedResponse(401, currentSessionEpoch())
    read.resolve(guestSession())
    await settle()

    expect(authApi.resolveSession).toHaveBeenCalledOnce()
    expect(listener).toHaveBeenCalledOnce()
  })

  it('does not start a check for the successor from a late 401 of the confirming read', async () => {
    // Finding: the confirmation's own 401 went through the shared handler. Once
    // the browser holds another identity that old 401 started a check for the
    // new person, decided against a session it never asked about.
    installBrowserApiInterceptors()
    const listener = watchExpiry()
    syncSessionIdentity('principal-1')

    const gate = deferred<void>()
    vi.mocked(authApi.resolveSession).mockImplementation(async (_selection, options) => {
      await gate.promise
      // The real client interceptor sees this 401 with the options the
      // lifecycle sent.
      await Iam.getIamContext({
        baseUrl: 'http://api.test',
        fetch: () => Promise.resolve(new Response('unauthorized', { status: 401 })),
        ...options,
      })
      throw new Error('unauthorized')
    })

    reportUnauthorizedResponse(401, currentSessionEpoch())
    // The browser signs in as someone else while the read is still running.
    syncSessionIdentity('principal-2')
    gate.resolve()
    await settle()

    expect(authApi.resolveSession).toHaveBeenCalledOnce()
    expect(listener).not.toHaveBeenCalled()
  })

  it('treats an applied guest answer as an identity boundary', () => {
    syncSessionIdentity('principal-1')
    const signedIn = currentSessionEpoch()
    syncSessionIdentity('principal-1')
    expect(currentSessionEpoch()).toBe(signedIn)

    // The answer named nobody: the session it replaced has ended, so a read
    // started under it may no longer apply.
    syncSessionIdentity(null)
    const guest = currentSessionEpoch()
    expect(guest).not.toBe(signedIn)
    // A second guest answer is still not a transition.
    syncSessionIdentity(null)
    expect(currentSessionEpoch()).toBe(guest)

    // An explicit sign-out invalidates what was pending even from guest.
    markSessionSignedOut()
    const signedOut = currentSessionEpoch()
    expect(signedOut).not.toBe(guest)
    // ...and a guest answer at startup is still not a transition.
    syncSessionIdentity(null)
    expect(currentSessionEpoch()).toBe(signedOut)
  })

  it('stays silent for a 401 when nobody is signed in', () => {
    // A rejected sign-in attempt is an ordinary failed request, not an expiry.
    const listener = watchExpiry()

    reportUnauthorizedResponse(401, currentSessionEpoch())

    expect(authApi.resolveSession).not.toHaveBeenCalled()
    expect(listener).not.toHaveBeenCalled()
  })

  it('stays silent for a 401 arriving after a deliberate sign-out', () => {
    const listener = watchExpiry()
    syncSessionIdentity('principal-1')
    markSessionSignedOut()

    reportUnauthorizedResponse(401, currentSessionEpoch())

    expect(authApi.resolveSession).not.toHaveBeenCalled()
    expect(listener).not.toHaveBeenCalled()
  })

  it('ignores statuses that do not mean the session ended', () => {
    const listener = watchExpiry()
    syncSessionIdentity('principal-1')

    for (const status of [0, 400, 403, 404, 429, 500, 503]) {
      reportUnauthorizedResponse(status, currentSessionEpoch())
    }

    expect(authApi.resolveSession).not.toHaveBeenCalled()
    expect(listener).not.toHaveBeenCalled()
  })

  it('re-arms after a new sign-in', async () => {
    const listener = watchExpiry()
    syncSessionIdentity('principal-1')
    vi.mocked(authApi.resolveSession).mockResolvedValue(guestSession())

    reportUnauthorizedResponse(401, currentSessionEpoch())
    await settle()
    syncSessionIdentity('principal-2')
    reportUnauthorizedResponse(401, currentSessionEpoch())
    await settle()

    expect(listener).toHaveBeenCalledTimes(2)
  })

  it('expires the session from a generated-client 401 without replaying the request', async () => {
    const listener = watchExpiry()
    installBrowserApiInterceptors()
    syncSessionIdentity('principal-1')
    vi.mocked(authApi.resolveSession).mockResolvedValue(guestSession())
    const request = vi.fn(() =>
      Promise.resolve(
        new Response(JSON.stringify({ detail: 'unauthorized' }), {
          status: 401,
          headers: { 'Content-Type': 'application/json' },
        }),
      ),
    )

    const result = await client.get({
      // The app ships an empty baseUrl (same-origin); under Node the request
      // needs an absolute origin to parse at all.
      baseUrl: 'http://api.test',
      url: '/v1/anything',
      fetch: request,
    })
    await settle()

    expect(listener).toHaveBeenCalledTimes(1)
    // The caller keeps its own failure; nothing is sent again.
    expect(result.error).toEqual({ detail: 'unauthorized' })
    expect(request).toHaveBeenCalledOnce()
  })

  it('classifies HTTP denial from the browser client without confirming on 403', async () => {
    installBrowserApiInterceptors()
    syncSessionIdentity('principal-1')

    const result = await client.get({
      baseUrl: 'http://api.test',
      url: '/v1/anything',
      fetch: async () => new Response('Forbidden', { status: 403 }),
    })

    expect(result.response?.status).toBe(403)
    expect(isDeniedQueryError(result.error)).toBe(true)
    expect(authApi.resolveSession).not.toHaveBeenCalled()
  })

  it('does not expire the session on a transport failure with no response', async () => {
    const listener = watchExpiry()
    installBrowserApiInterceptors()
    syncSessionIdentity('principal-1')

    await client.get({
      baseUrl: 'http://api.test',
      url: '/v1/anything',
      fetch: () => Promise.reject(new Error('network down')),
    })

    expect(authApi.resolveSession).not.toHaveBeenCalled()
    expect(listener).not.toHaveBeenCalled()
  })
})
