import { act, renderHook, waitFor } from '@testing-library/react'
import { beforeEach, describe, expect, it } from 'vitest'

import {
  getTableStateStorageKey,
  isStorageRecord,
  parseNumberOption,
  parseStringOption,
  parseTableSort,
  useTableState,
  type TableSortState,
} from './useTableState'

const PAGE_SIZES = [25, 50] as const
const SORT_KEYS = ['name', 'status'] as const

type DemoTableState = {
  pageSize: (typeof PAGE_SIZES)[number]
  density: 'compact' | 'comfortable'
  sort: TableSortState<(typeof SORT_KEYS)[number]>
}

const DEFAULT_STATE: DemoTableState = {
  pageSize: 25,
  density: 'compact',
  sort: null,
}

function parseDemoTableState(raw: unknown): DemoTableState {
  const record = isStorageRecord(raw) ? raw : {}
  return {
    pageSize: parseNumberOption(record.pageSize, PAGE_SIZES, DEFAULT_STATE.pageSize),
    density: parseStringOption(
      record.density,
      ['compact', 'comfortable'] as const,
      DEFAULT_STATE.density,
    ),
    sort: parseTableSort(record.sort, SORT_KEYS, DEFAULT_STATE.sort),
  }
}

describe('useTableState', () => {
  beforeEach(() => {
    localStorage.clear()
  })

  it('ignores a legacy storage key while persisting through its v1 key', async () => {
    localStorage.setItem(
      'ironrag_table_state:demo.table',
      JSON.stringify({
        pageSize: 50,
        density: 'comfortable',
        sort: { key: 'status', direction: 'desc' },
      }),
    )
    const storageKey = getTableStateStorageKey('demo.table')

    const { result } = renderHook(() =>
      useTableState<DemoTableState>({
        tableId: 'demo.table',
        defaultValue: DEFAULT_STATE,
        parse: parseDemoTableState,
      }),
    )

    expect(result.current[0]).toEqual(DEFAULT_STATE)

    act(() =>
      result.current[1]({
        pageSize: 50,
        density: 'comfortable',
        sort: { key: 'status', direction: 'desc' },
      }),
    )

    await waitFor(() => {
      expect(JSON.parse(localStorage.getItem(storageKey) ?? 'null')).toEqual({
        pageSize: 50,
        density: 'comfortable',
        sort: { key: 'status', direction: 'desc' },
      })
    })
  })

  it('restores valid table state and writes updates', async () => {
    const storageKey = getTableStateStorageKey('demo.table')
    localStorage.setItem(
      storageKey,
      JSON.stringify({
        pageSize: 50,
        density: 'comfortable',
        sort: { key: 'status', direction: 'desc' },
      }),
    )

    const { result } = renderHook(() =>
      useTableState<DemoTableState>({
        tableId: 'demo.table',
        defaultValue: DEFAULT_STATE,
        parse: parseDemoTableState,
      }),
    )

    expect(result.current[0]).toEqual({
      pageSize: 50,
      density: 'comfortable',
      sort: { key: 'status', direction: 'desc' },
    })

    act(() =>
      result.current[1]({
        pageSize: 25,
        density: 'compact',
        sort: { key: 'name', direction: 'asc' },
      }),
    )

    await waitFor(() => {
      expect(JSON.parse(localStorage.getItem(storageKey) ?? 'null')).toEqual({
        pageSize: 25,
        density: 'compact',
        sort: { key: 'name', direction: 'asc' },
      })
    })
  })

  it('falls back when stored state is malformed', () => {
    localStorage.setItem(
      getTableStateStorageKey('demo.table'),
      JSON.stringify({ pageSize: 999, sort: { key: 'unknown', direction: 'asc' } }),
    )

    const { result } = renderHook(() =>
      useTableState<DemoTableState>({
        tableId: 'demo.table',
        defaultValue: DEFAULT_STATE,
        parse: parseDemoTableState,
      }),
    )

    expect(result.current[0]).toEqual(DEFAULT_STATE)
  })

  it('keeps each principal table state under its own storage key', () => {
    const firstKey = getTableStateStorageKey('demo.table', 'principal-a')
    expect(firstKey).not.toBe(getTableStateStorageKey('demo.table'))
    localStorage.setItem(
      firstKey,
      JSON.stringify({
        pageSize: 50,
        density: 'comfortable',
        sort: { key: 'status', direction: 'desc' },
      }),
    )

    const first = renderHook(() =>
      useTableState<DemoTableState>({
        tableId: 'demo.table',
        defaultValue: DEFAULT_STATE,
        parse: parseDemoTableState,
        principalId: 'principal-a',
      }),
    )
    const second = renderHook(() =>
      useTableState<DemoTableState>({
        tableId: 'demo.table',
        defaultValue: DEFAULT_STATE,
        parse: parseDemoTableState,
        principalId: 'principal-b',
      }),
    )

    expect(first.result.current[0]).toEqual({
      pageSize: 50,
      density: 'comfortable',
      sort: { key: 'status', direction: 'desc' },
    })
    expect(second.result.current[0]).toEqual(DEFAULT_STATE)
  })

  it('reads the next principal state on key change without writing the old value under it', async () => {
    const keyA = getTableStateStorageKey('demo.table', 'principal-a')
    const keyB = getTableStateStorageKey('demo.table', 'principal-b')
    const stateA: DemoTableState = {
      pageSize: 50,
      density: 'comfortable',
      sort: { key: 'status', direction: 'desc' },
    }
    const stateB: DemoTableState = {
      pageSize: 25,
      density: 'compact',
      sort: { key: 'name', direction: 'asc' },
    }
    localStorage.setItem(keyA, JSON.stringify(stateA))
    localStorage.setItem(keyB, JSON.stringify(stateB))

    const view = renderHook(
      ({ principalId }) =>
        useTableState<DemoTableState>({
          tableId: 'demo.table',
          defaultValue: DEFAULT_STATE,
          parse: parseDemoTableState,
          principalId,
        }),
      { initialProps: { principalId: 'principal-a' } },
    )
    expect(view.result.current[0]).toEqual(stateA)

    view.rerender({ principalId: 'principal-b' })
    expect(view.result.current[0]).toEqual(stateB)
    expect(JSON.parse(localStorage.getItem(keyB) ?? 'null')).toEqual(stateB)
    expect(JSON.parse(localStorage.getItem(keyA) ?? 'null')).toEqual(stateA)

    const nextA: DemoTableState = {
      pageSize: 25,
      density: 'compact',
      sort: null,
    }
    act(() => view.result.current[1](nextA))
    await waitFor(() => {
      expect(JSON.parse(localStorage.getItem(keyB) ?? 'null')).toEqual(nextA)
    })
    expect(JSON.parse(localStorage.getItem(keyA) ?? 'null')).toEqual(stateA)
  })
})
