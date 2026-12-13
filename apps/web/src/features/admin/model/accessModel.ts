import type { IamPermissionKind, TokenResponse } from '@/shared/api/generated'
import type { APIToken } from '@/shared/types'
import { mapToken } from './adminAdapter'

export type TokenScope = 'workspace' | 'library'
export type TokenExpiry = '30' | '90' | '365' | 'never'

const LIBRARY_PERMISSIONS: readonly IamPermissionKind[] = [
  'library_read',
  'library_write',
  'document_read',
  'document_write',
  'connector_admin',
  'binding_admin',
  'query_run',
]

const WORKSPACE_PERMISSIONS: readonly IamPermissionKind[] = [
  'workspace_admin',
  'workspace_read',
  ...LIBRARY_PERMISSIONS,
  'credential_admin',
  'ops_read',
  'audit_read',
]

export function permissionsForScope(scope: TokenScope): readonly IamPermissionKind[] {
  return scope === 'workspace' ? WORKSPACE_PERMISSIONS : LIBRARY_PERMISSIONS
}

export function mapAdminToken(raw: TokenResponse, now = Date.now()): APIToken {
  const token = mapToken(raw)
  if (
    token.status === 'active' &&
    token.expiresAt !== undefined &&
    new Date(token.expiresAt).getTime() < now
  ) {
    return { ...token, status: 'expired' }
  }
  return token
}

export function expiresAtFromDateInput(value: string): string | null {
  return value ? new Date(`${value}T00:00:00.000Z`).toISOString() : null
}

export function dateInputFromExpiresAt(value: string | undefined): string {
  return value?.slice(0, 10) ?? ''
}
