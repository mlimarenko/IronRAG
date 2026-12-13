import type { WebBoundaryPolicy, WebIngestMode, WebIngestRunListItem } from '@/shared/api'
import type { CreateWebIngestRunRequest, WebIngestPolicy } from '@/shared/api/generated'
import {
  isSubdomainBoundaryAvailableForSeed,
  isWebBoundaryPolicy,
  normalizeWebIngestSeedUrlInput,
} from './webIngestBoundary'
import {
  ruleText,
  validateWebRules,
  type PatternError,
  type RuleField,
} from '@/shared/lib/webIngestPatterns'

export const WEB_INGEST_LIMITS = {
  maxDepth: { min: 0, max: 100 },
  maxPages: { min: 1, max: 10_000 },
} as const

type LimitField = keyof typeof WEB_INGEST_LIMITS
export type WebIngestFormValues = Record<RuleField | LimitField, string> & {
  seedUrl: string
  mode: WebIngestMode
  boundaryPolicy: WebBoundaryPolicy
}
export type WebIngestRequest = Omit<CreateWebIngestRunRequest, 'libraryId'>
export type WebIngestFormError =
  | { code: 'seedUrlRequired' | 'invalidUrl' | 'webLimitInteger' }
  | { code: 'webLimitRange'; min: number; max: number }
  | PatternError

export function initialWebIngestForm(
  policy: WebIngestPolicy,
  run?: WebIngestRunListItem,
): WebIngestFormValues {
  return {
    seedUrl: run?.seedUrl ?? '',
    mode: run?.mode === 'single_page' ? 'single_page' : 'recursive_crawl',
    boundaryPolicy:
      run && isWebBoundaryPolicy(run.boundaryPolicy) ? run.boundaryPolicy : 'same_host',
    maxDepth: String(run?.maxDepth ?? 3),
    maxPages: String(run?.maxPages ?? 100),
    ...ruleText(run ?? policy),
  }
}

export function webRulesChanged(saved: WebIngestPolicy, next: WebIngestPolicy): boolean {
  const before = ruleText(saved)
  const after = ruleText(next)
  return (Object.keys(before) as RuleField[]).some((key) => before[key] !== after[key])
}

export function validateWebIngestForm(values: WebIngestFormValues, saved: WebIngestPolicy) {
  const recursive = values.mode === 'recursive_crawl'
  const { rules, errors: ruleErrors } = validateWebRules(values, saved, recursive)
  const errors: Partial<Record<keyof WebIngestFormValues, WebIngestFormError>> = ruleErrors
  const seedUrl = normalizeWebIngestSeedUrlInput(values.seedUrl)
  if (!seedUrl) errors.seedUrl = { code: values.seedUrl.trim() ? 'invalidUrl' : 'seedUrlRequired' }

  function limit(field: LimitField) {
    const text = values[field].trim()
    const value = Number(text)
    const { min, max } = WEB_INGEST_LIMITS[field]
    if (!/^-?\d+$/.test(text)) errors[field] = { code: 'webLimitInteger' }
    else if (value < min || value > max) errors[field] = { code: 'webLimitRange', min, max }
    return value
  }

  const maxDepth = recursive ? limit('maxDepth') : 0
  const maxPages = recursive ? limit('maxPages') : 1
  const boundaryPolicy =
    !recursive ||
    (values.boundaryPolicy === 'same_host_and_subdomains' &&
      !isSubdomainBoundaryAvailableForSeed(values.seedUrl))
      ? 'same_host'
      : values.boundaryPolicy
  const request: WebIngestRequest | null =
    seedUrl && rules && Object.keys(errors).length === 0
      ? { seedUrl, mode: values.mode, boundaryPolicy, maxDepth, maxPages, ...rules }
      : null
  return { errors, rules, request, boundaryPolicy }
}
