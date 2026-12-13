import type { WebIngestPattern, WebIngestUrlFilter } from '@/shared/api/generated'
import { normalizeWebIngestSeedUrlInput } from './webIngestBoundary'

export type WebIngestFilterEvaluation =
  | {
      status: 'invalid_url'
      passes: false
      normalizedUrl: null
      matchKind: null
      matchedPattern: null
    }
  | {
      status: 'blocked'
      passes: false
      normalizedUrl: string
      matchKind: 'block'
      matchedPattern: WebIngestPattern
    }
  | {
      status: 'no_allow_match'
      passes: false
      normalizedUrl: string
      matchKind: null
      matchedPattern: null
    }
  | {
      status: 'allowed'
      passes: true
      normalizedUrl: string
      matchKind: 'allow'
      matchedPattern: WebIngestPattern
    }
  | {
      status: 'allowed_without_rules'
      passes: true
      normalizedUrl: string
      matchKind: null
      matchedPattern: null
    }

function wildcardMatches(pattern: string, candidate: string): boolean {
  let patternIndex = 0
  let candidateIndex = 0
  let starIndex = -1
  let starCandidateIndex = 0

  while (candidateIndex < candidate.length) {
    if (
      patternIndex < pattern.length &&
      (pattern[patternIndex] === candidate[candidateIndex] || pattern[patternIndex] === '?')
    ) {
      patternIndex += 1
      candidateIndex += 1
    } else if (patternIndex < pattern.length && pattern[patternIndex] === '*') {
      starIndex = patternIndex
      patternIndex += 1
      starCandidateIndex = candidateIndex
    } else if (starIndex >= 0) {
      patternIndex = starIndex + 1
      starCandidateIndex += 1
      candidateIndex = starCandidateIndex
    } else {
      return false
    }
  }

  while (patternIndex < pattern.length && pattern[patternIndex] === '*') {
    patternIndex += 1
  }

  return patternIndex === pattern.length
}

function matchWebIngestPattern(url: string, parsedUrl: URL, pattern: WebIngestPattern): boolean {
  switch (pattern.kind) {
    case 'url_prefix':
      return url.startsWith(pattern.value)
    case 'path_prefix':
      return parsedUrl.pathname.startsWith(pattern.value)
    case 'glob':
      return wildcardMatches(pattern.value, url)
    default:
      return false
  }
}

function findMatchedPattern(
  url: string,
  parsedUrl: URL,
  patterns: WebIngestPattern[],
): WebIngestPattern | null {
  return patterns.find((pattern) => matchWebIngestPattern(url, parsedUrl, pattern)) ?? null
}

export function evaluateWebIngestUrlFilter(
  urlText: string,
  filter: WebIngestUrlFilter,
): WebIngestFilterEvaluation {
  const url = normalizeWebIngestSeedUrlInput(urlText)
  if (!url) {
    return {
      status: 'invalid_url',
      passes: false,
      normalizedUrl: null,
      matchKind: null,
      matchedPattern: null,
    }
  }
  const parsedUrl = new URL(url)

  const blockedPattern = findMatchedPattern(url, parsedUrl, filter.blockPatterns)
  if (blockedPattern) {
    return {
      status: 'blocked',
      passes: false,
      normalizedUrl: url,
      matchKind: 'block',
      matchedPattern: blockedPattern,
    }
  }

  if (filter.allowPatterns.length === 0) {
    return {
      status: 'allowed_without_rules',
      passes: true,
      normalizedUrl: url,
      matchKind: null,
      matchedPattern: null,
    }
  }

  const allowedPattern = findMatchedPattern(url, parsedUrl, filter.allowPatterns)
  if (allowedPattern) {
    return {
      status: 'allowed',
      passes: true,
      normalizedUrl: url,
      matchKind: 'allow',
      matchedPattern: allowedPattern,
    }
  }

  return {
    status: 'no_allow_match',
    passes: false,
    normalizedUrl: url,
    matchKind: null,
    matchedPattern: null,
  }
}
