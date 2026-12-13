import type {
  AiAccountResponse,
  AiBindingResponse,
  AiScopeKind,
  ModelCatalogEntryResponse,
  ModelPricing,
  ProviderCatalogEntryResponse,
} from '@/shared/api/generated'
import { parseModelCatalogResponse } from '@/shared/api/admin'
import type {
  AIAccount,
  AIBinding,
  AIBindingState,
  AIModelOption,
  AIProvider,
} from '@/shared/types/index'
import {
  hasStoredApiKeySummary,
  resolveProviderBaseUrlPolicy,
  resolveProviderCredentialPolicy,
  resolveProviderModelDiscovery,
} from '@/shared/lib/ai-provider'
import { parseReasoningCapability, type ReasoningCapability } from './reasoningCapability'

function normalizeArray<T>(value: T[] | null | undefined): T[] {
  return Array.isArray(value) ? value : []
}

function scopeKind(value: AiScopeKind) {
  if (value === 'instance' || value === 'workspace' || value === 'library') {
    return value
  }
  throw new Error(`AI response has invalid scopeKind: ${value}`)
}

function optionalNumber(value: number | null | undefined) {
  return value ?? undefined
}

export type AdminModelOption = AIModelOption & {
  pricing: ModelPricing | null
  /**
   * The exact pair reasoning capability this catalog row confirms, projected
   * from its `metadataJson` for the binding selector. Display/selection only;
   * the server owns validation.
   */
  reasoningCapability: ReasoningCapability
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return Boolean(value && typeof value === 'object' && !Array.isArray(value))
}

function parseExtraParams(value: unknown) {
  if (!value) {
    return undefined
  }
  if (isRecord(value)) {
    return value
  }
  return undefined
}

function parseBindingState(value: string): AIBindingState {
  if (value === 'active' || value === 'invalid' || value === 'disabled') {
    return value
  }
  throw new Error(`AI response has invalid bindingState: ${value}`)
}

function parseProviderLifecycleState(
  value: ProviderCatalogEntryResponse['lifecycleState'],
): AIProvider['lifecycleState'] {
  switch (value) {
    case 'active':
    case 'deprecated':
    case 'disabled':
      return value
    default:
      return 'preview'
  }
}

function mapProvider(raw: ProviderCatalogEntryResponse): AIProvider {
  const credentialPolicy = resolveProviderCredentialPolicy(raw)
  const baseUrlPolicy = resolveProviderBaseUrlPolicy(raw)
  const modelDiscovery = resolveProviderModelDiscovery(raw)

  return {
    id: raw.id,
    displayName: raw.displayName,
    kind: raw.providerKind,
    apiStyle: raw.apiStyle,
    lifecycleState: parseProviderLifecycleState(raw.lifecycleState),
    ...(raw.defaultBaseUrl ? { defaultBaseUrl: raw.defaultBaseUrl } : {}),
    apiKeyRequired: credentialPolicy.apiKeyRequired,
    baseUrlRequired: credentialPolicy.baseUrlRequired,
    credentialPolicy,
    baseUrlPolicy,
    modelDiscovery,
    capabilities: raw.capabilities,
    runtime: raw.runtime,
    uiHints:
      raw.uiHints && typeof raw.uiHints === 'object' && !Array.isArray(raw.uiHints)
        ? (raw.uiHints as Record<string, unknown>)
        : {},
    // `code` is absent on providers an operator created by hand, so the card
    // falls back to the server's prose rather than rendering a missing key.
    // A hand-made provider declares no kind either, and the safe reading is
    // the capability gap: it never promises a listing that does not exist.
    purposeGaps: (raw.purposeGaps ?? []).map((gap) => ({
      purpose: gap.purpose,
      kind: gap.kind ?? 'provider_cannot',
      code: gap.code ?? '',
      reason: gap.reason,
    })),
    modelCount: 0,
    credentialCount: 0,
  }
}

function mapAccount(raw: AiAccountResponse, providers: AIProvider[]): AIAccount {
  const provider = providers.find((entry) => entry.id === raw.providerCatalogId) ?? {
    displayName: 'Unknown',
    kind: 'unknown',
  }
  return {
    id: raw.id,
    scopeKind: scopeKind(raw.scopeKind),
    ...(raw.workspaceId ? { workspaceId: raw.workspaceId } : {}),
    ...(raw.libraryId ? { libraryId: raw.libraryId } : {}),
    providerId: raw.providerCatalogId ?? '',
    providerName: provider.displayName,
    providerKind: provider.kind,
    ...('id' in provider ? { provider } : {}),
    label: raw.label ?? '',
    state:
      raw.credentialState === 'active' ||
      raw.credentialState === 'invalid' ||
      raw.credentialState === 'revoked'
        ? raw.credentialState
        : 'unchecked',
    createdAt: raw.createdAt ?? '',
    updatedAt: raw.updatedAt ?? '',
    ...(raw.baseUrl ? { baseUrl: raw.baseUrl } : {}),
    apiKeySummary: hasStoredApiKeySummary(raw.apiKeySummary) ? (raw.apiKeySummary ?? '') : '',
  }
}

function mapModelOption(raw: ModelCatalogEntryResponse): AdminModelOption {
  return {
    id: raw.id,
    providerCatalogId: raw.providerCatalogId,
    modelName: raw.modelName,
    allowedBindingPurposes: raw.allowedBindingPurposes,
    ...(optionalNumber(raw.contextWindow) !== undefined
      ? { contextWindow: raw.contextWindow as number }
      : {}),
    ...(optionalNumber(raw.maxOutputTokens) !== undefined
      ? { maxOutputTokens: raw.maxOutputTokens as number }
      : {}),
    lifecycleState:
      raw.lifecycleState === 'active' ||
      raw.lifecycleState === 'preview' ||
      raw.lifecycleState === 'deprecated' ||
      raw.lifecycleState === 'disabled'
        ? raw.lifecycleState
        : 'active',
    availabilityState: raw.availabilityState,
    availableAccountIds: raw.availableAccountIds,
    reasoningCapability: parseReasoningCapability(raw.metadataJson),
    seeded: Boolean(
      raw.metadataJson &&
      typeof raw.metadataJson === 'object' &&
      'seedSource' in (raw.metadataJson as Record<string, unknown>),
    ),
    pricing: raw.pricing ?? null,
  }
}

function mapBinding(raw: AiBindingResponse): AIBinding {
  const extraParams = parseExtraParams(raw.extraParametersJson)
  return {
    id: raw.id,
    scopeKind: scopeKind(raw.scopeKind),
    ...(raw.workspaceId ? { workspaceId: raw.workspaceId } : {}),
    ...(raw.libraryId ? { libraryId: raw.libraryId } : {}),
    purpose: raw.bindingPurpose,
    accountId: raw.accountId,
    modelCatalogId: raw.modelCatalogId ?? '',
    ...(raw.systemPrompt ? { systemPrompt: raw.systemPrompt } : {}),
    ...(optionalNumber(raw.temperature) !== undefined
      ? { temperature: raw.temperature as number }
      : {}),
    ...(optionalNumber(raw.topP) !== undefined ? { topP: raw.topP as number } : {}),
    ...(optionalNumber(raw.maxOutputTokensOverride) !== undefined
      ? { maxOutputTokens: raw.maxOutputTokensOverride as number }
      : {}),
    ...(extraParams !== undefined ? { extraParams } : {}),
    state: parseBindingState(raw.bindingState),
  }
}

export function mapProviderList(
  raw: ProviderCatalogEntryResponse[] | null | undefined,
): AIProvider[] {
  return normalizeArray(raw).map(mapProvider)
}

export function mapModelList(
  raw: ModelCatalogEntryResponse[] | null | undefined,
): AdminModelOption[] {
  return parseModelCatalogResponse(raw ?? []).map(mapModelOption)
}

export function mapAccountList(
  raw: AiAccountResponse[] | null | undefined,
  providers: AIProvider[],
): AIAccount[] {
  return normalizeArray(raw).map((entry) => mapAccount(entry, providers))
}

export function mapBindingList(raw: AiBindingResponse[] | null | undefined): AIBinding[] {
  return normalizeArray(raw).map(mapBinding)
}
