import { useCallback, useMemo } from 'react'

import { useApp } from '@/shared/contexts/app-context'
import type { Role } from '@/shared/types'

// Capabilities control which actions the UI offers. Each endpoint still enforces access.
type Capability =
  // viewer+ (everyone authenticated)
  | 'documents.view'
  | 'graph.view'
  | 'assistant.ask'
  // operator+ — library authoring
  | 'library.create'
  | 'library.edit'
  | 'library.delete'
  | 'content.upload'
  | 'content.ingest'
  | 'content.edit'
  // admin only — system surfaces
  | 'workspace.manage'
  | 'admin.access'
  | 'system.manage'
  | 'ai.configure'
  | 'pricing.manage'
  | 'queue.manage'
  | 'users.manage'
  // developer mode is available to every signed-in user (per-user toggle)
  | 'devmode.toggle'

const VIEWER_CAPABILITIES: readonly Capability[] = [
  'documents.view',
  'graph.view',
  'assistant.ask',
  'devmode.toggle',
]

const OPERATOR_CAPABILITIES: readonly Capability[] = [
  ...VIEWER_CAPABILITIES,
  'library.create',
  'library.edit',
  'library.delete',
  'content.upload',
  'content.ingest',
  'content.edit',
]

const ADMIN_CAPABILITIES: readonly Capability[] = [
  ...OPERATOR_CAPABILITIES,
  'workspace.manage',
  'admin.access',
  'system.manage',
  'ai.configure',
  'pricing.manage',
  'queue.manage',
  'users.manage',
]

const ROLE_CAPABILITIES: Record<Role, ReadonlySet<Capability>> = {
  viewer: new Set(VIEWER_CAPABILITIES),
  operator: new Set(OPERATOR_CAPABILITIES),
  admin: new Set(ADMIN_CAPABILITIES),
}

/**
 * Returns the current user's role, defaulting to the least-privileged
 * `viewer` when there is no resolved session yet. Fail-closed: an unknown or
 * absent role never grants more than a viewer.
 */
function useRole(): Role {
  const { user } = useApp()
  return user?.role ?? 'viewer'
}

export interface UseCanResult {
  /** The resolved role for the current session (fail-closed to `viewer`). */
  role: Role
  /** True when the current role grants `capability`. */
  can: (capability: Capability) => boolean
  /** True when the role grants every listed capability. */
  canAll: (...capabilities: Capability[]) => boolean
  /** True when the role grants at least one listed capability. */
  canAny: (...capabilities: Capability[]) => boolean
  /** Convenience flags for the three tiers, for terse JSX guards. */
  isViewer: boolean
  isOperator: boolean
  isAdmin: boolean
}

/**
 * Primary capability hook. Example:
 *
 *   const { can, isAdmin } = useCan();
 *   if (can('library.edit')) { …render upload affordance… }
 *   {can('admin.access') && <AdminEntry />}
 */
export function useCan(): UseCanResult {
  const role = useRole()

  const granted = ROLE_CAPABILITIES[role] ?? ROLE_CAPABILITIES.viewer

  const can = useCallback((capability: Capability) => granted.has(capability), [granted])

  const canAll = useCallback(
    (...capabilities: Capability[]) => capabilities.every((c) => granted.has(c)),
    [granted],
  )

  const canAny = useCallback(
    (...capabilities: Capability[]) => capabilities.some((c) => granted.has(c)),
    [granted],
  )

  return useMemo(
    () => ({
      role,
      can,
      canAll,
      canAny,
      isViewer: role === 'viewer',
      isOperator: role === 'operator',
      isAdmin: role === 'admin',
    }),
    [role, can, canAll, canAny],
  )
}
