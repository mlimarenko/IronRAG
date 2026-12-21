import type { WebIngestPattern, WebIngestPolicy } from '@/shared/api/generated'

export class PatternError extends Error {
  constructor(
    readonly code: 'empty' | 'tooLong' | 'path' | 'url' | 'kind',
    readonly line: number,
  ) {
    super(code)
  }
}

export function formatWebIngestPattern(pattern: WebIngestPattern) {
  return `${pattern.kind}:${pattern.value}`
}

export function formatWebIngestPatterns(patterns: WebIngestPattern[]) {
  return patterns.map(formatWebIngestPattern).join('\n')
}

function inferPatternKind(text: string): { kind: string; value: string } {
  const separator = text.indexOf(':')
  const isUrl = /^https?:\/\//i.test(text)
  if (separator > 0 && !isUrl) {
    return {
      kind: text.slice(0, separator).trim(),
      value: text.slice(separator + 1).trim(),
    }
  }
  if (isUrl) return { kind: 'url_prefix', value: text }
  if (text.startsWith('/')) return { kind: 'path_prefix', value: text }
  return { kind: 'glob', value: text }
}

function validatePatternValue(kind: string, value: string, line: number): WebIngestPattern {
  if (kind !== 'path_prefix' && kind !== 'url_prefix' && kind !== 'glob') {
    throw new PatternError('kind', line)
  }
  if (!value) throw new PatternError('empty', line)
  if (new TextEncoder().encode(value).length > 2048) throw new PatternError('tooLong', line)
  if (kind === 'path_prefix' && !value.startsWith('/')) throw new PatternError('path', line)
  if (kind === 'url_prefix' && !URL.canParse(value)) throw new PatternError('url', line)
  return { kind, value }
}

function parsePatternLine(text: string, line: number): WebIngestPattern {
  const { kind, value } = inferPatternKind(text)
  return validatePatternValue(kind, value, line)
}

export function parseWebIngestPatternText(text: string, previous: WebIngestPattern[] = []) {
  // Editing one line must not erase the origin of other imported rules.
  const saved = new Map(previous.map((pattern) => [formatWebIngestPattern(pattern), pattern]))
  const patterns = new Map<string, WebIngestPattern>()
  for (const [index, raw] of text.split(/\r?\n/).entries()) {
    const line = raw.trim()
    if (!line) continue
    const pattern = parsePatternLine(line, index + 1)
    const key = formatWebIngestPattern(pattern)
    patterns.set(key, saved.get(key) ?? pattern)
  }
  return [...patterns.values()]
}

export function ruleText({ crawlFilter, materializationFilter }: WebIngestPolicy) {
  return {
    crawlAllow: formatWebIngestPatterns(crawlFilter.allowPatterns),
    crawlBlock: formatWebIngestPatterns(crawlFilter.blockPatterns),
    materializationAllow: formatWebIngestPatterns(materializationFilter.allowPatterns),
    materializationBlock: formatWebIngestPatterns(materializationFilter.blockPatterns),
  }
}

export type WebRuleValues = ReturnType<typeof ruleText>
export type RuleField = keyof WebRuleValues

export function validateWebRules(
  values: WebRuleValues,
  saved: WebIngestPolicy,
  recursive: boolean,
) {
  const errors: Partial<Record<RuleField, PatternError>> = {}
  function patterns(group: 'crawl' | 'materialization', kind: 'allow' | 'block') {
    const field = `${group}${kind === 'allow' ? 'Allow' : 'Block'}` as const
    try {
      return parseWebIngestPatternText(values[field], saved[`${group}Filter`][`${kind}Patterns`])
    } catch (error) {
      if (!(error instanceof PatternError)) throw error
      errors[field] = error
      return []
    }
  }

  // The library update replaces both filters. Never save a hidden crawl draft.
  const crawlFilter = recursive
    ? { allowPatterns: patterns('crawl', 'allow'), blockPatterns: patterns('crawl', 'block') }
    : saved.crawlFilter
  const materializationFilter = {
    allowPatterns: patterns('materialization', 'allow'),
    blockPatterns: patterns('materialization', 'block'),
  }
  const rules = Object.keys(errors).length ? null : { crawlFilter, materializationFilter }
  return { errors, rules }
}
