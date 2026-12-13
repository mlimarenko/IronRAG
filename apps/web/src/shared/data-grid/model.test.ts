import { describe, expect, it } from 'vitest'
import {
  numberFacet,
  parseGridFilters,
  parseGridSort,
  serializeGridFilters,
  textFacet,
} from './gridUrl'
import {
  buildGridFacets,
  gridFacetKey,
  gridFacetValue,
  gridPageCount,
  reduceGridState,
  resolveGridData,
  sortGridRows,
} from './model'
import { createGridState } from './useDataGridState'
import type { GridColumn, GridValue } from './types'

type Row = { id: string; name: string; amount: number | null; active: boolean }
const rows: Row[] = [
  { id: 'b', name: 'Beta', amount: 10, active: true },
  { id: 'a', name: 'Alpha', amount: 2, active: false },
  { id: 'c', name: 'Gamma', amount: null, active: true },
  { id: 'd', name: 'Delta', amount: 2, active: true },
]
const columns: GridColumn<Row>[] = [
  { id: 'name', label: 'Name', value: (row) => row.name },
  { id: 'amount', label: 'Amount', value: (row) => row.amount },
  {
    id: 'active',
    label: 'Status',
    value: (row) => row.active,
    displayText: (row) => (row.active ? 'Enabled' : 'Disabled'),
  },
]
const rowId = (row: Row) => row.id

describe('typed grid facets', () => {
  it.each([null, 'null', '∅', 'number:2', '', 2, true, false] satisfies GridValue[])(
    'round trips %s without type collisions',
    (value) => {
      expect(gridFacetValue(gridFacetKey(value))).toBe(value)
    },
  )
  it('keeps values with identical string representations in distinct buckets', () => {
    expect(new Set([null, 'null', 2, '2', true, 'true'].map(gridFacetKey)).size).toBe(6)
  })
  it.each(['number:', 'number:NaN', 'number:Infinity', 'boolean:yes', 'raw'])(
    'rejects invalid state keys: %s',
    (key) => {
      expect(() => gridFacetValue(key)).toThrow('Invalid grid facet key')
    },
  )
  it.each([NaN, Infinity, -Infinity])('rejects non-finite raw numbers', (value) => {
    expect(() => gridFacetKey(value)).toThrow('must be finite')
  })
})

describe('shared grid URLs', () => {
  const facets = { name: textFacet, amount: numberFacet }

  it('ignores malformed selections without dropping valid keys or inventing nulls', () => {
    for (const raw of [null, '', 'not json', '[]', '42', 'null', '"text"', '{"name":"x"}']) {
      expect(parseGridFilters(raw, facets)).toEqual({})
    }
    const raw = JSON.stringify({
      name: ['null', null, 'string:null', 'number:2', 'invalid'],
      amount: ['string:abc', 'number:NaN', 'number:0', 2],
      unknown: ['string:x'],
      constructor: ['string:x'],
    })
    expect(parseGridFilters(raw, facets)).toEqual({
      name: ['null', 'string:null'],
      amount: ['number:0'],
    })
    expect(serializeGridFilters({ name: [], amount: [] })).toBeNull()
  })

  it('rejects unknown columns, invalid directions and extra sort fields', () => {
    for (const raw of [
      null,
      'missing:asc',
      'constructor:asc',
      'name:sideways',
      'name:asc:',
      'amount:desc:asc',
    ]) {
      expect(parseGridSort(raw, facets)).toBeNull()
    }
  })
})

describe('whole-set grid processing', () => {
  it('sorts numbers numerically, ties by stable ID, and leaves NULL last in either direction', () => {
    expect(
      sortGridRows(rows, columns, { columnId: 'amount', direction: 'asc' }, rowId).map(rowId),
    ).toEqual(['a', 'd', 'b', 'c'])
    expect(
      sortGridRows(rows, columns, { columnId: 'amount', direction: 'desc' }, rowId).map(rowId),
    ).toEqual(['b', 'a', 'd', 'c'])
    expect(rows.map(rowId)).toEqual(['b', 'a', 'c', 'd'])
  })
  it('applies OR within values and AND across columns before pagination', () => {
    const state = createGridState({
      pageSize: 1,
      filters: { amount: [gridFacetKey(2), gridFacetKey(10)], active: [gridFacetKey(true)] },
    })
    const result = resolveGridData(rows, columns, state, rowId)
    expect(result.total).toBe(2)
    expect(result.rows.map(rowId)).toEqual(['b'])
    expect(result.pageCount).toBe(2)
  })
  it.each(['  gAMma  ', '10', 'disabled'])(
    'searches all displayed and raw values across the complete set: %s',
    (search) => {
      const result = resolveGridData(rows, columns, createGridState({ search, pageSize: 1 }), rowId)
      expect(result.total).toBe(1)
    },
  )
  it('does not narrow available facet values to the current page or to the column itself', () => {
    const state = createGridState({
      pageSize: 1,
      filters: { amount: [gridFacetKey(2)], active: [gridFacetKey(true)] },
    })
    const facets = buildGridFacets(rows, columns, state)
    expect(facets.amount?.map((option) => [option.value, option.count])).toEqual([
      [2, 1],
      [10, 1],
      [null, 1],
    ])
    expect(facets.active?.map((option) => [option.value, option.count])).toEqual([
      [false, 1],
      [true, 1],
    ])
  })
  it('applies global search to facets and preserves a selected zero-count value for clearing', () => {
    const facets = buildGridFacets(
      rows,
      columns,
      createGridState({ search: 'Beta', filters: { amount: [gridFacetKey(2)] } }),
    )
    expect(facets.amount).toEqual(
      expect.arrayContaining([
        expect.objectContaining({ value: 10, count: 1 }),
        expect.objectContaining({ value: 2, count: 0 }),
      ]),
    )
  })
  it('clamps a stale page after the source shrinks without claiming the dataset is empty', () => {
    const result = resolveGridData(rows, columns, createGridState({ page: 50, pageSize: 2 }), rowId)
    expect(result.rows.map(rowId)).toEqual(['c', 'd'])
    expect(result).toMatchObject({ page: 2, shown: { from: 3, to: 4 } })
    expect(result.total).toBe(4)
  })
})

describe('controlled grid transitions', () => {
  it('resets pagination for search, sort, filter and page-size changes without mutating inputs', () => {
    const state = createGridState({ page: 3 })
    const actions = [
      { type: 'search', value: 'Beta' },
      { type: 'sort', columnId: 'amount', direction: 'desc' },
      { type: 'toggleFilter', columnId: 'amount', key: gridFacetKey(2) },
      { type: 'pageSize', pageSize: 50 },
    ] as const
    for (const action of actions) expect(reduceGridState(state, action).page).toBe(1)
    expect(state.page).toBe(3)
    expect(state.filters).toEqual({})
  })
  it('toggle removal deletes an empty constraint and leaves other columns alone', () => {
    const state = createGridState({
      filters: { amount: [gridFacetKey(2)], active: [gridFacetKey(true)] },
    })
    expect(
      reduceGridState(state, { type: 'toggleFilter', columnId: 'amount', key: gridFacetKey(2) })
        .filters,
    ).toEqual({ active: [gridFacetKey(true)] })
  })
})

describe('sortValue', () => {
  it.each(['asc', 'desc'] as const)(
    'keeps raw NULL last before formatting sort labels (%s)',
    (direction) => {
      const column: GridColumn<{ id: string; value: string | null }> = {
        id: 'nullable',
        label: 'Nullable',
        value: (row) => row.value,
        sortValue: (row) => (row.value === null ? '' : row.value),
      }
      const source = [
        { id: 'null', value: null },
        { id: 'known', value: 'Visible' },
      ]
      expect(
        sortGridRows(source, [column], { columnId: 'nullable', direction }, (row) => row.id).map(
          (row) => row.id,
        ),
      ).toEqual(['known', 'null'])
    },
  )
  type StageRow = { id: string; stage: string }
  const stageRows: StageRow[] = [
    { id: 'chunk', stage: 'chunk_content' },
    { id: 'vector', stage: 'embed_chunk' },
  ]
  const comparator = (label: (row: StageRow) => string): GridColumn<StageRow> => ({
    id: 'stage',
    label: 'Stage',
    value: (row) => row.stage,
    displayText: label,
    sortValue: label,
  })

  it('orders by the display label, not the stored raw value, in both directions', () => {
    // Raw tokens sort chunk_content < embed_chunk; their Russian labels invert
    // that ('Нарезка…' > 'Векторизация…'), so a value-only sort would
    // contradict the visible order.
    const labels: Record<string, string> = {
      chunk_content: 'Нарезка на сегменты',
      embed_chunk: 'Векторизация сегментов',
    }
    const column = comparator((row) => labels[row.stage] ?? row.stage)
    expect(
      sortGridRows(
        stageRows,
        [column],
        { columnId: 'stage', direction: 'asc' },
        (row) => row.id,
      ).map((row) => row.id),
    ).toEqual(['vector', 'chunk'])
    expect(
      sortGridRows(
        stageRows,
        [column],
        { columnId: 'stage', direction: 'desc' },
        (row) => row.id,
      ).map((row) => row.id),
    ).toEqual(['chunk', 'vector'])
  })

  it('falls back to the raw value when no sortValue is supplied', () => {
    const plain: GridColumn<StageRow>[] = [
      { id: 'stage', label: 'Stage', value: (row) => row.stage },
    ]
    expect(
      sortGridRows(stageRows, plain, { columnId: 'stage', direction: 'asc' }, (row) => row.id).map(
        (row) => row.id,
      ),
    ).toEqual(['chunk', 'vector'])
  })
})

describe('sort fallbacks and ties', () => {
  it('returns the declared order when there is no sort or the column is unknown', () => {
    expect(sortGridRows(rows, columns, null, rowId)).toBe(rows)
    expect(sortGridRows(rows, columns, { columnId: 'missing', direction: 'asc' }, rowId)).toBe(rows)
  })

  it('orders two NULL cells by row id and equal row ids by their declared position', () => {
    const nulls: Row[] = [
      { id: 'b', name: 'Beta copy', amount: null, active: true },
      { id: 'a', name: 'Alpha copy', amount: null, active: true },
    ]
    expect(
      sortGridRows(nulls, columns, { columnId: 'amount', direction: 'desc' }, rowId).map(rowId),
    ).toEqual(['a', 'b'])

    const twins: Row[] = [
      { id: 'same', name: 'First', amount: null, active: true },
      { id: 'same', name: 'Second', amount: null, active: true },
    ]
    expect(
      sortGridRows(twins, columns, { columnId: 'amount', direction: 'asc' }, rowId).map(
        (row) => row.name,
      ),
    ).toEqual(['First', 'Second'])
  })

  it('orders facet values that compare equal by their typed key', () => {
    type TypedRow = { id: string; value: GridValue }
    const typed: TypedRow[] = [
      { id: 'string', value: '2' },
      { id: 'number', value: 2 },
    ]
    const column: GridColumn<TypedRow> = { id: 'typed', label: 'Typed', value: (row) => row.value }
    // `String(2)` and `'2'` compare equal, so only the type prefix separates them.
    expect(
      buildGridFacets(typed, [column], createGridState()).typed?.map((option) => option.key),
    ).toEqual([gridFacetKey(2), gridFacetKey('2')])
  })

  it('reports one page for an empty set and never divides by a zero page size', () => {
    expect(gridPageCount(0, 10)).toBe(1)
    expect(gridPageCount(5, 0)).toBe(1)
    expect(gridPageCount(11, 5)).toBe(3)
  })

  it('indexes a custom searchText instead of the displayed text', () => {
    const aliased: GridColumn<Row>[] = [
      {
        id: 'name',
        label: 'Name',
        value: (row) => row.name,
        searchText: (row) => (row.name === 'Beta' ? 'second letter' : ''),
      },
    ]
    expect(
      resolveGridData(rows, aliased, createGridState({ search: 'second letter' }), rowId).rows.map(
        rowId,
      ),
    ).toEqual(['b'])
    expect(resolveGridData(rows, aliased, createGridState({ search: 'Beta' }), rowId).total).toBe(0)
  })
})

describe('facet selection', () => {
  it('prints a selected zero-count NULL bucket without inventing a label', () => {
    const facets = buildGridFacets(
      rows.filter((row) => row.amount !== null),
      columns,
      createGridState({ filters: { amount: [gridFacetKey(null), gridFacetKey(2)] } }),
    )
    expect(facets.amount).toEqual(
      expect.arrayContaining([expect.objectContaining({ value: null, count: 0, label: '' })]),
    )
  })
})

describe('clearing grid state', () => {
  it('clears the sort only for the sorted column and returns the same state otherwise', () => {
    const sorted = createGridState({ page: 4, sort: { columnId: 'amount', direction: 'desc' } })
    expect(reduceGridState(sorted, { type: 'clearSort', columnId: 'amount' })).toEqual({
      ...sorted,
      sort: null,
      page: 1,
    })
    expect(reduceGridState(sorted, { type: 'clearSort', columnId: 'name' })).toBe(sorted)
  })

  it('clears one column filter and tolerates a column that has none', () => {
    const state = createGridState({
      page: 3,
      filters: { amount: [gridFacetKey(2)], active: [gridFacetKey(true)] },
    })
    expect(reduceGridState(state, { type: 'clearColumnFilter', columnId: 'amount' })).toEqual({
      ...state,
      filters: { active: [gridFacetKey(true)] },
      page: 1,
    })
    expect(reduceGridState(state, { type: 'clearColumnFilter', columnId: 'name' })).toBe(state)
  })

  it('clears every filter at once', () => {
    const state = createGridState({ page: 3, filters: { amount: [gridFacetKey(2)] } })
    expect(reduceGridState(state, { type: 'clearFilters' })).toEqual({
      ...state,
      filters: {},
      page: 1,
    })
  })

  it('clamps a requested page to the first page', () => {
    expect(reduceGridState(createGridState({ page: 3 }), { type: 'page', page: 0 }).page).toBe(1)
    expect(reduceGridState(createGridState(), { type: 'page', page: 5 }).page).toBe(5)
  })
})
