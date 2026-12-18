import { describe, expect, it } from 'vitest'

import {
  orderTableColumns,
  parseTableColumnPreferences,
  pinnedColumnOffsets,
  TABLE_COLUMN_MAX_WIDTH,
  TABLE_COLUMN_MIN_WIDTH,
  tableColumnWidth,
} from './table-columns'

const columns = [
  { id: 'name', width: 220 },
  { id: 'status', width: 150 },
  { id: 'cost', width: 110 },
]

describe('table column preferences', () => {
  it('orders known columns first and appends columns added later', () => {
    expect(
      orderTableColumns(columns, ['cost', 'removed', 'name', 'cost']).map((c) => c.id),
    ).toEqual(['cost', 'name', 'status'])
  })

  it('parses only current column ids and clamps stored widths', () => {
    expect(
      parseTableColumnPreferences(
        {
          hidden: ['status', 'removed', 'status'],
          order: ['cost', 42, 'name', 'removed'],
          widths: { cost: 9999, name: 4, status: 'wide', removed: 120 },
          pinned: ['name', 'removed'],
        },
        columns.map((column) => column.id),
      ),
    ).toEqual({
      hidden: ['status'],
      order: ['cost', 'name'],
      widths: { cost: TABLE_COLUMN_MAX_WIDTH, name: TABLE_COLUMN_MIN_WIDTH },
      pinned: ['name'],
    })
  })

  it('falls back through the saved width, column width and default', () => {
    expect(tableColumnWidth(220, 180)).toBe(180)
    expect(tableColumnWidth(220, undefined)).toBe(220)
    expect(tableColumnWidth(undefined, undefined)).toBe(160)
  })

  it('keeps the same pins when two fitting columns swap around a skipped pin', () => {
    const pinned = new Set(['name', 'status', 'cost'])
    const moved = orderTableColumns(columns, ['cost', 'status', 'name'])
    expect([...pinnedColumnOffsets(moved, pinned, (column) => column.width, 418)]).toEqual([
      ['cost', 0],
      ['name', 110],
    ])
  })

  it('keeps pinned offsets inside the scrollport, leaving space for other columns', () => {
    const pinned = new Set(['name', 'status', 'cost'])
    const offsets = pinnedColumnOffsets(columns, pinned, (column) => column.width, 320)
    expect([...offsets]).toEqual([['name', 0]])

    const unbounded = pinnedColumnOffsets(columns, pinned, (column) => column.width, 0)
    expect([...unbounded]).toEqual([
      ['name', 0],
      ['status', 220],
      ['cost', 370],
    ])

    // A narrow pinned column later in the list still fits beside the reserved slice.
    expect([
      ...pinnedColumnOffsets(columns, new Set(['cost']), (column) => column.width, 320),
    ]).toEqual([['cost', 0]])
  })
})
