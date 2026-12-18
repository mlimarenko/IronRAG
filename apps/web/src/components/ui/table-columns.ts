export const TABLE_COLUMN_MIN_WIDTH = 80
export const TABLE_COLUMN_MAX_WIDTH = 600
export const TABLE_COLUMN_DEFAULT_WIDTH = 160
export const TABLE_COLUMN_PINNED_RESERVE = 88

/**
 * The persisted, user-owned layout of a table. Arrays keep the value JSON-safe
 * for storage; the table converts them to sets for lookups.
 */
export interface TableColumnPreferences {
  hidden: readonly string[]
  order: readonly string[]
  widths: Readonly<Record<string, number>>
  pinned: readonly string[]
}

export const DEFAULT_TABLE_COLUMN_PREFERENCES: TableColumnPreferences = {
  hidden: [],
  order: [],
  widths: {},
  pinned: [],
}

export function clampTableColumnWidth(width: number): number {
  if (!Number.isFinite(width)) return TABLE_COLUMN_DEFAULT_WIDTH
  return Math.min(TABLE_COLUMN_MAX_WIDTH, Math.max(TABLE_COLUMN_MIN_WIDTH, Math.round(width)))
}

export function tableColumnWidth(
  columnWidth: number | undefined,
  preferredWidth: number | undefined,
): number {
  if (preferredWidth !== undefined && Number.isFinite(preferredWidth)) {
    return clampTableColumnWidth(preferredWidth)
  }
  if (columnWidth !== undefined && Number.isFinite(columnWidth)) {
    return clampTableColumnWidth(columnWidth)
  }
  return TABLE_COLUMN_DEFAULT_WIDTH
}

/**
 * Stored order first, then any column the schema gained since the preferences
 * were saved. Unknown stored ids are ignored rather than inventing columns.
 */
export function orderTableColumns<Column extends { id: string }>(
  columns: readonly Column[],
  order: readonly string[],
): Column[] {
  const byId = new Map(columns.map((column) => [column.id, column]))
  const used = new Set<string>()
  const ordered: Column[] = []
  for (const id of order) {
    const column = byId.get(id)
    if (!column || used.has(id)) continue
    ordered.push(column)
    used.add(id)
  }
  for (const column of columns) {
    if (used.has(column.id)) continue
    ordered.push(column)
  }
  return ordered
}

/**
 * Sticky start offsets for the pinned columns that fit beside a usable slice of
 * the scrollport. A non-positive width means layout was not measurable (tests),
 * so every pinned column keeps its natural offset.
 */
export function pinnedColumnOffsets<Column extends { id: string }>(
  columns: readonly Column[],
  pinned: ReadonlySet<string>,
  widthOf: (column: Column) => number,
  availableWidth: number,
): Map<string, number> {
  const limit =
    availableWidth > 0 ? Math.max(0, availableWidth - TABLE_COLUMN_PINNED_RESERVE) : Infinity
  // Pin order decides which columns fit; display order only decides their offsets.
  const widths = new Map(
    columns.filter((column) => pinned.has(column.id)).map((column) => [column.id, widthOf(column)]),
  )
  let remaining = limit
  for (const id of pinned) {
    const width = widths.get(id)
    if (width === undefined) continue
    if (width > remaining) widths.delete(id)
    else remaining -= width
  }
  const offsets = new Map<string, number>()
  let offset = 0
  for (const [id, width] of widths) {
    offsets.set(id, offset)
    offset += width
  }
  return offsets
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

function knownIds(value: unknown, known: ReadonlySet<string>): string[] {
  if (!Array.isArray(value)) return []
  const ids: string[] = []
  for (const entry of value) {
    if (typeof entry !== 'string' || !known.has(entry) || ids.includes(entry)) continue
    ids.push(entry)
  }
  return ids
}

/** Parse stored preferences into the current column vocabulary, dropping bad values. */
export function parseTableColumnPreferences(
  raw: unknown,
  columnIds: readonly string[],
): TableColumnPreferences {
  const known = new Set(columnIds)
  const record = isRecord(raw) ? raw : {}
  const widths: Record<string, number> = {}
  if (isRecord(record.widths)) {
    for (const [id, value] of Object.entries(record.widths)) {
      if (!known.has(id) || typeof value !== 'number' || !Number.isFinite(value)) continue
      widths[id] = clampTableColumnWidth(value)
    }
  }
  return {
    hidden: knownIds(record.hidden, known),
    order: knownIds(record.order, known),
    widths,
    pinned: knownIds(record.pinned, known),
  }
}
