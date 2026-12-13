import { useCallback, useState } from 'react'
import type { GridNavigation, GridState } from './types'

export const DEFAULT_GRID_PAGE_SIZE = 25

/** A fresh grid state, overridable per screen. Nothing is persisted here. */
export function createGridState(overrides: Partial<GridState> = {}): GridState {
  return {
    search: '',
    sort: null,
    filters: {},
    page: 1,
    pageSize: DEFAULT_GRID_PAGE_SIZE,
    ...overrides,
  }
}

/**
 * The one owner of grid state for an uncontrolled screen. The transitions live
 * in the grid's reducer; this hook stores only its controlled result.
 * Nothing is written to storage: table *preferences* are
 * `useTableState`'s job, query state is not a preference.
 */
export function useDataGridState(initial?: Partial<GridState>) {
  const [state, setState] = useState<GridState>(() => createGridState(initial))
  return { state, setState }
}

export function useGridCursor(scopeKey: string) {
  const [history, setHistory] = useState<{
    scopeKey: string
    pages: { cursor: string; offset: number }[]
  } | null>(null)
  const reset = useCallback(() => setHistory(null), [])
  if (history && history.scopeKey !== scopeKey) reset()

  const pages = history?.scopeKey === scopeKey ? history.pages : []
  const current = pages.at(-1)
  function navigation(count: number, next: string | null | undefined): GridNavigation {
    // A server can return a continuation before filling the requested page.
    const offset = current?.offset ?? 0
    const to = offset + count
    return {
      shown: count ? { from: offset + 1, to } : null,
      canPrevious: Boolean(current),
      canNext: Boolean(next),
      onPrevious: () => setHistory({ scopeKey, pages: pages.slice(0, -1) }),
      onNext: () => {
        if (next) setHistory({ scopeKey, pages: [...pages, { cursor: next, offset: to }] })
      },
    }
  }
  return { cursor: current?.cursor ?? null, reset, navigation }
}
