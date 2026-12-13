import { afterEach, describe, expect, it, vi } from 'vitest'

import { adminApi } from '@/shared/api'
import type { ModelCatalogEntryResponse } from '@/shared/api/generated'
import { fetchBindingModelCard, isOperation } from './api'
import { scopeBody } from './utils'

describe('AI admin query invalidation', () => {
  it('matches only the exact generated operation id', () => {
    const matchesAccounts = isOperation('listAiAccounts')

    expect(
      matchesAccounts({ queryKey: [{ _id: 'listAiAccounts', query: { scopeKind: 'library' } }] }),
    ).toBe(true)
    expect(
      matchesAccounts({ queryKey: [{ _id: 'getAiAccount', path: { accountId: 'account-1' } }] }),
    ).toBe(false)
    expect(matchesAccounts({ queryKey: ['listAiAccounts'] })).toBe(false)
  })
})

describe('AI admin scope requests', () => {
  it('uses the same scope shape for instance, workspace, and library writes', () => {
    const context = { workspaceId: 'workspace-1', libraryId: 'library-1' }

    expect(scopeBody('instance', context)).toEqual({ scopeKind: 'instance' })
    expect(scopeBody('workspace', context)).toEqual({
      scopeKind: 'workspace',
      workspaceId: 'workspace-1',
    })
    expect(scopeBody('library', context)).toEqual({
      scopeKind: 'library',
      workspaceId: 'workspace-1',
      libraryId: 'library-1',
    })
  })
})

describe('binding model card reads', () => {
  const identity = { modelId: 'model-1', providerCatalogId: 'provider-1', modelName: 'Model One' }
  const card: ModelCatalogEntryResponse = {
    id: identity.modelId,
    providerCatalogId: identity.providerCatalogId,
    modelName: identity.modelName,
    lifecycleState: 'active',
    allowedBindingPurposes: ['agent'],
    availabilityState: 'available',
    availableAccountIds: [],
    metadataJson: {},
    contextWindow: 131072,
    maxOutputTokens: 8192,
    pricing: {
      currencyCode: 'USD',
      inputPricePer1m: '0',
      cachedInputPricePer1m: null,
      cacheWriteInputPricePer1m: null,
      outputPricePer1m: '2',
    },
  }

  afterEach(() => {
    vi.restoreAllMocks()
  })

  it('returns the card only when it describes the selected identity', async () => {
    const getModel = vi.spyOn(adminApi, 'getModel').mockResolvedValue(card)
    await expect(fetchBindingModelCard(identity)).resolves.toMatchObject({
      lifecycleState: 'active',
      purposes: ['agent'],
    })

    getModel.mockResolvedValue({ ...card, id: 'model-2' })
    await expect(fetchBindingModelCard(identity)).resolves.toBeNull()
  })
})
