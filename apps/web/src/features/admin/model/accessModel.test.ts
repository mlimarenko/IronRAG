import { describe, expect, it } from 'vitest'
import type { TokenResponse } from '@/shared/api/generated'
import {
  dateInputFromExpiresAt,
  expiresAtFromDateInput,
  mapAdminToken,
  permissionsForScope,
} from './accessModel'

const ACTIVE_TOKEN: TokenResponse = {
  principalId: 'token-1',
  label: 'Automation',
  tokenPrefix: 'inrg_example',
  status: 'active',
  expiresAt: '2026-08-08T00:00:00.000Z',
  scope: { kind: 'workspace', libraries: [] },
  grants: [],
}

describe('accessModel', () => {
  it('derives expiration on the client without changing the wire status', () => {
    expect(mapAdminToken(ACTIVE_TOKEN, Date.parse('2026-08-09T00:00:00.000Z')).status).toBe(
      'expired',
    )
    expect(ACTIVE_TOKEN.status).toBe('active')
  })

  it('offers only the grants accepted for each token scope', () => {
    const library = permissionsForScope('library')
    const workspace = permissionsForScope('workspace')
    expect(library).toEqual([
      'library_read',
      'library_write',
      'document_read',
      'document_write',
      'connector_admin',
      'binding_admin',
      'query_run',
    ])
    expect(workspace).toEqual(expect.arrayContaining([...library]))
    expect(workspace.filter((permission) => !library.includes(permission))).toEqual([
      'workspace_admin',
      'workspace_read',
      'credential_admin',
      'ops_read',
      'audit_read',
    ])
  })

  it('converts editable expiry dates consistently', () => {
    expect(expiresAtFromDateInput('2027-01-02')).toBe('2027-01-02T00:00:00.000Z')
    expect(expiresAtFromDateInput('')).toBeNull()
    expect(dateInputFromExpiresAt('2027-01-02T11:00:00.000Z')).toBe('2027-01-02')
  })
})
