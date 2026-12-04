import { authApi, sessionPrincipalId } from './auth'
import { client } from './generated/client.gen'
import { installQueryErrorStatusInterceptor } from './runtime'

// A scoped endpoint can return 401 for a valid reader. Confirm their identity
// without replaying the denied request, which may have been a submitted turn.

type SessionExpiredListener = () => void

/** How long the identity read may take before the identity counts as unproven. */
export const IDENTITY_CONFIRMATION_TIMEOUT_MS = 5_000

// Marks the lifecycle's own identity read on the request it sends, so the error
// interceptor can tell its 401 apart from a screen's.
const SESSION_CONFIRMATION_META = 'sessionConfirmation'

const listeners = new Set<SessionExpiredListener>()

let signedInPrincipal: string | null = null
// A late reply after sign-out cannot clear a new check or expire the next user.
let checkingGeneration: number | null = null
let sessionGeneration = 0

/**
 * Synchronize the lifecycle with the identity boundary the shell just applied.
 *
 * `null` means the answer named nobody, which is a boundary like any other: the
 * session it replaced has ended, so its slower answers must not restore it.
 * Repeating the identity already in force — a scope refresh for the same
 * person, a second guest answer at startup — is not a transition and leaves a
 * running check alone.
 */
export function syncSessionIdentity(principalId: string | null): void {
  if (signedInPrincipal === principalId) return
  signedInPrincipal = principalId
  sessionGeneration += 1
}

/**
 * The epoch of the shell's session. A read started under an older epoch answers
 * for a shell that no longer exists — a sign-out, an expiry or an applied
 * identity happened while it ran — so neither its result may be applied nor the
 * follow-up request it would send.
 */
export function currentSessionEpoch(): number {
  return sessionGeneration
}

/**
 * End the session on purpose (sign-out) or because it expired.
 *
 * Always a new epoch, so a sign-in or a scope read that was still pending under
 * the previous one cannot apply afterwards — even when nobody was signed in.
 */
export function markSessionSignedOut(): void {
  signedInPrincipal = null
  sessionGeneration += 1
}

export function subscribeToSessionExpired(listener: SessionExpiredListener): () => void {
  listeners.add(listener)
  return () => {
    listeners.delete(listener)
  }
}

/**
 * Funnel one HTTP status into the session lifecycle.
 *
 * Only a 401 on a signed-in browser starts an identity confirmation, and only
 * one confirmation runs at a time however many requests report at once.
 */
export function reportUnauthorizedResponse(status: number, issuingEpoch: number): void {
  if (status !== 401 || issuingEpoch !== sessionGeneration) return
  const expected = signedInPrincipal
  if (expected === null || checkingGeneration === sessionGeneration) return
  const generation = sessionGeneration
  checkingGeneration = generation
  void confirmIdentity(expected).then((confirmed) => {
    if (generation !== sessionGeneration) return
    checkingGeneration = null
    if (!confirmed) expireSession()
  })
}

/**
 * Is `expected` still the principal this browser is signed in as?
 *
 * Only an authenticated answer naming exactly that principal proves it. A guest
 * or setup answer, another or unreadable principal, a rejection and a read that
 * misses its deadline all leave the identity unproven, and an unproven identity
 * fails closed.
 */
async function confirmIdentity(expected: string): Promise<boolean> {
  const controller = new AbortController()
  const deadline = setTimeout(() => controller.abort(), IDENTITY_CONFIRMATION_TIMEOUT_MS)
  try {
    // No scope hint: the question is who this browser is, not where they were.
    const session = await authApi.resolveSession(
      {},
      {
        signal: controller.signal,
        meta: { [SESSION_CONFIRMATION_META]: true },
      },
    )
    return sessionPrincipalId(session) === expected
  } catch {
    return false
  } finally {
    clearTimeout(deadline)
  }
}

/**
 * End the signed-in session. The state flips before any listener runs, so a
 * request that reports a further 401 while listeners react cannot expire it
 * twice.
 */
function expireSession(): void {
  if (signedInPrincipal === null) return
  markSessionSignedOut()
  // A listener is free to unsubscribe (or subscribe) while the loop runs, so
  // the set is snapshotted rather than iterated live.
  for (const listener of Array.from(listeners)) listener()
}

/** Install both failure handlers on the shared browser client before its first request. */
export function installBrowserApiInterceptors(): void {
  const issuingEpochs = new WeakMap<Request, number>()
  client.interceptors.request.use((request) => {
    issuingEpochs.set(request, currentSessionEpoch())
    return request
  })
  client.interceptors.error.use((error, response, request, options) => {
    // The confirming read answers through `confirmIdentity`, never here: its
    // 401 arriving after someone else signed in would otherwise start a second
    // check for the successor, decided against a session it never asked about.
    const issuingEpoch = request ? issuingEpochs.get(request) : undefined
    if (!isSessionConfirmation(options) && issuingEpoch !== undefined) {
      // `response` is undefined for transport failures (offline, DNS, abort);
      // only a real HTTP status can mean the session ended.
      reportUnauthorizedResponse(response?.status ?? 0, issuingEpoch)
    }
    return error
  })
  installQueryErrorStatusInterceptor(client)
}

/** Did this request carry the lifecycle's own identity-read marker? */
function isSessionConfirmation(options: unknown): boolean {
  const meta = (options as { meta?: Record<string, unknown> } | undefined)?.meta
  return meta?.[SESSION_CONFIRMATION_META] === true
}
