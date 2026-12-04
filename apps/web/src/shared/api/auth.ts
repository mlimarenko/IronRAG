import { Iam } from './generated'
import { unwrap } from './runtime'
import type {
  BootstrapSetupRequest,
  BootstrapStatus,
  IamPreferencesResponse,
  LoginSessionRequest,
  SessionResolveResponse,
  SessionResponse,
} from './generated'

export type BootstrapSetup = BootstrapSetupRequest
export type { BootstrapProviderBindingBundle } from './generated'
export type { BootstrapStatus, SessionResolveResponse, SessionResponse }

export interface SessionSelection {
  activeWorkspaceId?: string
  activeLibraryId?: string
}

/** The shell may describe the IAM principal but cannot establish a session on its own. */
export function sessionPrincipalId(session: SessionResolveResponse): string | null {
  if (session.mode !== 'authenticated') return null
  const id = session.me?.principal?.id
  if (typeof id !== 'string' || !id.trim()) return null
  if (session.shellBootstrap && session.shellBootstrap.viewer?.principalId !== id) return null
  return id
}

function unwrapRequired<T>(
  result: { data?: T | undefined; error?: unknown; response?: Response | undefined },
  operation: string,
): T {
  const data = unwrap(result)
  if (data === undefined) {
    throw new Error(`${operation} returned no response body`)
  }
  return data
}

export const authApi = {
  getIamBootstrap: (): Promise<BootstrapStatus> =>
    Iam.getIamBootstrap().then((result) =>
      unwrapRequired<BootstrapStatus>(result, 'getIamBootstrap'),
    ),
  resolveSession: (
    selection: SessionSelection = {},
    options: { signal?: AbortSignal; meta?: Record<string, unknown> } = {},
  ): Promise<SessionResolveResponse> =>
    Iam.getIamContext({ query: selection, ...options }).then((result) =>
      unwrapRequired<SessionResolveResponse>(result, 'resolveSession'),
    ),
  login: (login: string, password: string): Promise<SessionResponse> => {
    const body: LoginSessionRequest = { login, password }
    return Iam.createIamSession({ body }).then((result) =>
      unwrapRequired<SessionResponse>(result, 'login'),
    )
  },
  logout: () =>
    Iam.deleteIamSession().then((result) => {
      unwrap(result)
    }),
  bootstrapSetup: (data: BootstrapSetupRequest): Promise<SessionResponse> =>
    Iam.createIamBootstrap({ body: data }).then((result) =>
      unwrapRequired<SessionResponse>(result, 'bootstrapSetup'),
    ),
  getIamPreferences: (): Promise<IamPreferencesResponse> =>
    Iam.getIamPreferences().then((result) =>
      unwrapRequired<IamPreferencesResponse>(result, 'getIamPreferences'),
    ),
  updateIamPreferences: (
    expectedPrincipalId: string,
    telemetryConsent: 'granted' | 'denied',
  ): Promise<IamPreferencesResponse> =>
    Iam.updateIamPreferences({ body: { expectedPrincipalId, telemetryConsent } }).then((result) =>
      unwrapRequired<IamPreferencesResponse>(result, 'updateIamPreferences'),
    ),
  seedIamPreferences: (
    expectedPrincipalId: string,
    telemetryConsent: 'granted' | 'denied',
  ): Promise<IamPreferencesResponse> =>
    Iam.seedIamPreferences({ body: { expectedPrincipalId, telemetryConsent } }).then((result) =>
      unwrapRequired<IamPreferencesResponse>(result, 'seedIamPreferences'),
    ),
}
