import { gridFacetValue } from './model'
import type { GridState } from './types'

export function textFacet(key: string) {
  const value = gridFacetValue(key)
  if (value === null || typeof value === 'string') return value
  throw new Error('Expected a text facet')
}

export function numberFacet(key: string) {
  const value = gridFacetValue(key)
  if (value === null || typeof value === 'number') return value
  throw new Error('Expected a numeric facet')
}

type FacetDecoders = Readonly<Record<string, (key: string) => unknown>>

export function parseGridSort(
  raw: string | null | undefined,
  columns: FacetDecoders,
): GridState['sort'] {
  if (!raw) return null
  const [columnId, direction, extra] = raw.split(':')
  if (!columnId || !Object.hasOwn(columns, columnId) || extra !== undefined) return null
  return direction === 'asc' || direction === 'desc' ? { columnId, direction } : null
}

export function parseGridFilters(
  raw: string | null | undefined,
  columns: FacetDecoders,
): GridState['filters'] {
  if (!raw) return {}
  let parsed: unknown
  try {
    parsed = JSON.parse(raw)
  } catch {
    return {}
  }
  if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) return {}
  const filters: GridState['filters'] = {}
  for (const [column, keys] of Object.entries(parsed)) {
    const decode = Object.hasOwn(columns, column) ? columns[column] : undefined
    if (!decode || !Array.isArray(keys)) continue
    const valid = keys.filter((key): key is string => {
      if (typeof key !== 'string') return false
      try {
        decode(key)
        return true
      } catch {
        return false
      }
    })
    if (valid.length) filters[column] = valid
  }
  return filters
}

export function serializeGridFilters(filters: GridState['filters']): string | null {
  const entries = Object.entries(filters).filter(([, keys]) => keys.length > 0)
  return entries.length ? JSON.stringify(Object.fromEntries(entries)) : null
}
