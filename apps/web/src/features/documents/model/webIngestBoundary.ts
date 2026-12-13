import type { WebBoundaryPolicy } from '@/shared/api'

const WEB_BOUNDARY_POLICIES: readonly WebBoundaryPolicy[] = [
  'same_host',
  'same_host_and_subdomains',
  'allow_external',
]

const WEB_BOUNDARY_POLICY_VALUES = new Set<string>(WEB_BOUNDARY_POLICIES)

type WebIngestSeedHostKind = 'empty' | 'invalid' | 'dns' | 'ip'

export function isWebBoundaryPolicy(value: string): value is WebBoundaryPolicy {
  return WEB_BOUNDARY_POLICY_VALUES.has(value)
}

export function normalizeWebIngestSeedUrlInput(value: string): string | null {
  const trimmed = value.trim()
  if (!trimmed || (/^[a-z][\w+.-]*:\/\//i.test(trimmed) && !/^https?:\/\//i.test(trimmed)))
    return null
  const candidate = /^https?:\/\//i.test(trimmed) ? trimmed : `https://${trimmed}`
  try {
    const url = new URL(candidate)
    return url.username || url.password ? null : url.toString()
  } catch {
    return null
  }
}

export function classifyWebIngestSeedHost(value: string): WebIngestSeedHostKind {
  const trimmed = value.trim()
  if (!trimmed) return 'empty'
  const normalized = normalizeWebIngestSeedUrlInput(trimmed)
  if (!normalized) return 'invalid'
  const host = new URL(normalized).hostname.replace(/^\[|\]$/g, '')
  if (host.includes(':') || isIpv4Host(host)) return 'ip'
  return 'dns'
}

export function isSubdomainBoundaryAvailableForSeed(value: string): boolean {
  return classifyWebIngestSeedHost(value) !== 'ip'
}

function isIpv4Host(host: string): boolean {
  const parts = host.split('.')
  return (
    parts.length === 4 &&
    parts.every((part) => {
      if (!/^\d{1,3}$/.test(part)) return false
      const octet = Number.parseInt(part, 10)
      return octet >= 0 && octet <= 255
    })
  )
}
