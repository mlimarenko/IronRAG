import { useMemo, type Dispatch, type SetStateAction } from 'react'

import { useLocalStorageState } from './useLocalStorageState'

const TABLE_STATE_STORAGE_PREFIX = 'ironrag.v1.table-state'

type TableSortDirection = 'asc' | 'desc'

export type TableSortState<SortKey extends string> = {
  key: SortKey
  direction: TableSortDirection
} | null

type UseTableStateOptions<T> = {
  tableId: string
  defaultValue: T
  parse: (raw: unknown) => T
  /** Table preferences belong to the signed-in principal, not the browser. */
  principalId?: string | undefined
}

export function getTableStateStorageKey(tableId: string, principalId?: string): string {
  const key = `${TABLE_STATE_STORAGE_PREFIX}:${tableId}`
  return principalId === undefined ? key : `${key}:${principalId}`
}

export function isStorageRecord(raw: unknown): raw is Record<string, unknown> {
  return typeof raw === 'object' && raw !== null && !Array.isArray(raw)
}

export function parseNumberOption<Option extends number>(
  raw: unknown,
  options: readonly Option[],
  fallback: Option,
): Option {
  return typeof raw === 'number' && options.includes(raw as Option) ? (raw as Option) : fallback
}

export function parseStringOption<Option extends string>(
  raw: unknown,
  options: readonly Option[],
  fallback: Option,
): Option {
  return typeof raw === 'string' && options.includes(raw as Option) ? (raw as Option) : fallback
}

export function parseTableSort<SortKey extends string>(
  raw: unknown,
  sortKeys: readonly SortKey[],
  fallback: TableSortState<SortKey>,
): TableSortState<SortKey> {
  if (!isStorageRecord(raw)) return fallback
  const key = raw.key
  const direction = raw.direction
  if (
    typeof key === 'string' &&
    sortKeys.includes(key as SortKey) &&
    (direction === 'asc' || direction === 'desc')
  ) {
    return { key: key as SortKey, direction }
  }
  return fallback
}

export function useTableState<T>({
  tableId,
  defaultValue,
  parse,
  principalId,
}: UseTableStateOptions<T>): [T, Dispatch<SetStateAction<T>>] {
  const storageKey = useMemo(
    () => getTableStateStorageKey(tableId, principalId),
    [principalId, tableId],
  )
  return useLocalStorageState({ key: storageKey, defaultValue, parse })
}
