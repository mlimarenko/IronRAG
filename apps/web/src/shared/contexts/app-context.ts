import { createContext, useContext } from 'react'

import type { BootstrapSetup } from '@/shared/api/auth'
import type { Library, Locale, User, Workspace } from '@/shared/types'

interface AppState {
  user: User | null
  workspaces: Workspace[]
  activeWorkspace: Workspace | null
  libraries: Library[]
  activeLibrary: Library | null
  locale: Locale
  isAuthenticated: boolean
  isBootstrapMode: boolean
  isBootstrapRequired: boolean
  /** Whether this deployment has a complete server-side SSO configuration. */
  ssoAvailable: boolean
  isLoading: boolean
  sessionError: string | null
  /** The server stopped accepting the session while the app was open. */
  isSessionExpired: boolean
}

/**
 * The shell that started an awaited write, captured before the await.
 *
 * A write only lands for the same identity and the newest selection intent.
 */
export interface SelectionWriteOwnership {
  identityIsCurrent: () => boolean
  selectionIsCurrent: () => boolean
}

export interface AppContextValue extends AppState {
  setUser: (user: User | null) => void
  setWorkspaces: (ws: Workspace[] | ((prev: Workspace[]) => Workspace[])) => void
  setActiveWorkspace: (ws: Workspace | null) => void
  setLibraries: (libs: Library[] | ((prev: Library[]) => Library[])) => void
  /** Select the exact scope. A stale workspace list may need an authorized bootstrap read. */
  setActiveLibrary: (lib: Library, ownsSelection?: () => boolean) => Promise<boolean>
  setLocale: (l: Locale) => void
  setIsBootstrapMode: (b: boolean) => void
  setIsBootstrapRequired: (b: boolean) => void
  /**
   * Land on a library named only by id, moving to the workspace that owns it.
   *
   * Takes no workspace: a library names its own, and a caller holding a bare id
   * (a link, a stored preference) has no authority to say which one it is.
   * Returns false only when that workspace is not one this viewer can see.
   */
  selectLibrary: (libraryId: string) => boolean
  /**
   * Start an explicit scope choice before awaiting work. A newer choice,
   * including one in the same workspace, supersedes it.
   */
  beginSelectionWrite: () => SelectionWriteOwnership
  login: (login: string, password: string) => Promise<void>
  logout: () => Promise<void>
  bootstrapSetup: (data: BootstrapSetup) => Promise<void>
  refreshSession: () => Promise<void>
}

export const AppContext = createContext<AppContextValue | null>(null)

export function useApp() {
  const ctx = useContext(AppContext)
  if (!ctx) throw new Error('useApp must be used within AppProvider')
  return ctx
}
