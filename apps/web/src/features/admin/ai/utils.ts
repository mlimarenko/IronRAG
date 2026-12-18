import type { UseQueryResult } from '@tanstack/react-query'
import type { TFunction } from 'i18next'

import { getApiProblem } from '@/shared/api'
import { lifecycleStateLabel } from '@/shared/lib/enumLabels'
import type { AIProvider, AIScopeKind } from '@/shared/types'
import type { AiScopeContext } from '../model/aiConfig'

/** Backend rejects only `disabled` and historical rows stay editable; new accounts allow `active` and `preview`. */
export function isProviderSelectableForAccount(
  lifecycleState: AIProvider['lifecycleState'],
): boolean {
  return lifecycleState === 'active' || lifecycleState === 'preview'
}

export function providerSelectLabel(
  provider: Pick<AIProvider, 'displayName' | 'lifecycleState'>,
  t: TFunction,
): string {
  return provider.lifecycleState === 'preview'
    ? `${provider.displayName} (${lifecycleStateLabel(provider.lifecycleState, t)})`
    : provider.displayName
}

export function editorRecord<T extends { id: string }>(
  id: string | null,
  query: Pick<UseQueryResult<T>, 'data' | 'isPending' | 'isFetching' | 'isError'>,
) {
  const loading = Boolean(id) && (query.isPending || query.isFetching)
  const record = !loading && !query.isError && query.data?.id === id ? query.data : undefined
  return { loading, record, unavailable: Boolean(id) && !loading && !record }
}

export function errorText(
  error: unknown,
  fallback: string,
  t: TFunction,
  operation: 'save' | 'delete' = 'save',
) {
  const problem = getApiProblem(error)
  if (problem?.status === 409) {
    return operation === 'delete'
      ? t('admin.aiPanel.messages.resourceInUse')
      : t('admin.aiPanel.messages.saveConflict')
  }
  if (error instanceof SyntaxError) return t('admin.aiPanel.messages.invalidJson')
  return fallback
}

export function providerBaseUrlIsEditable(provider: AIProvider) {
  return provider.credentialPolicy.baseUrlMode !== 'fixed' && provider.baseUrlPolicy.allowOverride
}

export function scopeBody(scope: AIScopeKind, context: AiScopeContext) {
  return {
    scopeKind: scope,
    ...(scope !== 'instance' && context.workspaceId ? { workspaceId: context.workspaceId } : {}),
    ...(scope === 'library' && context.libraryId ? { libraryId: context.libraryId } : {}),
  }
}

export function parseJsonObject(value: string): Record<string, unknown> | undefined {
  if (!value.trim()) return undefined
  const parsed = JSON.parse(value) as unknown
  if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) throw new SyntaxError('json')
  return parsed as Record<string, unknown>
}
