import { useState } from 'react'
import { act, render, screen, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { DEFAULT_TABLE_COLUMN_PREFERENCES, type TableColumnPreferences } from '@/components/ui'
import i18n from '@/shared/i18n'
import { chooseOption } from '@/shared/test/chooseOption'
import { DataGrid } from './DataGrid'
import { gridFacetKey } from './model'
import { createGridState, useDataGridState } from './useDataGridState'
import type { DataGridProps, GridColumn, GridState } from './types'

type Row = { id: string; name: string; amount: number | null }
const rows: Row[] = [
  { id: 'b', name: 'Beta', amount: 10 },
  { id: 'a', name: 'Alpha', amount: 2 },
  { id: 'c', name: 'Gamma', amount: null },
]
const columns: GridColumn<Row>[] = [
  { id: 'name', label: 'Name', value: (row) => row.name },
  { id: 'amount', label: 'Amount', value: (row) => row.amount },
]
const base = {
  rows,
  columns,
  rowId: (row: Row) => row.id,
  ariaLabel: 'Example records',
  searchPlaceholder: 'Find a record',
  emptyText: 'No records',
  noMatchText: 'No matching records',
}
function LocalGrid() {
  const grid = useDataGridState({ pageSize: 1 })
  return (
    <DataGrid
      {...base}
      state={grid.state}
      onStateChange={grid.setState}
      pageSizeOptions={[1, 25, 50]}
    />
  )
}

function header(name: RegExp): HTMLElement {
  return screen.getByRole('columnheader', { name })
}

const sortControl = (name: string) => within(header(new RegExp(name))).getAllByRole('button')[0]!

const filterControl = (name: string) =>
  within(header(new RegExp(name))).getByRole('button', { name: new RegExp(`^Values in ${name}`) })

async function openFilter(user: ReturnType<typeof userEvent.setup>, name: string) {
  await user.click(filterControl(name))
  return screen.getByRole('dialog', { name })
}

describe('DataGrid', () => {
  beforeEach(async () => {
    await i18n.changeLanguage('en')
  })
  it('searches rows outside the first page with one global input', async () => {
    render(<LocalGrid />)
    expect(screen.getAllByRole('searchbox')).toHaveLength(1)
    expect(within(screen.getByRole('table')).queryByText('Gamma')).toBeNull()
    await userEvent.setup().type(screen.getByRole('searchbox'), 'Gamma')
    expect(within(screen.getByRole('table')).getByText('Gamma')).toBeVisible()
    expect(within(screen.getByRole('table')).queryByText('Beta')).toBeNull()
  })
  it('sorts from a separate header control and exposes aria-sort', async () => {
    render(<LocalGrid />)
    const user = userEvent.setup()
    await user.click(sortControl('Amount'))
    expect(header(/Amount/)).toHaveAttribute('aria-sort', 'ascending')
    expect(within(screen.getByRole('table')).getByText('Alpha')).toBeVisible()
    await user.click(sortControl('Amount'))
    expect(header(/Amount/)).toHaveAttribute('aria-sort', 'descending')
    await user.click(sortControl('Amount'))
    expect(header(/Amount/)).not.toHaveAttribute('aria-sort')
  })
  it('preserves both facet toggles before the controlled owner commits a render', async () => {
    const initial = createGridState()
    let queued = initial
    const onStateChange = (update: GridState | ((current: GridState) => GridState)) => {
      queued = typeof update === 'function' ? update(queued) : update
    }
    const { rerender } = render(
      <DataGrid {...base} state={initial} onStateChange={onStateChange} />,
    )
    const user = userEvent.setup()
    const dialog = await openFilter(user, 'Name')
    await user.click(within(dialog).getByRole('checkbox', { name: /^Alpha/ }))
    await user.click(within(dialog).getByRole('checkbox', { name: /^Beta/ }))
    expect(queued.filters.name).toEqual([gridFacetKey('Alpha'), gridFacetKey('Beta')])
    rerender(<DataGrid {...base} state={queued} onStateChange={onStateChange} />)
    for (const name of ['Alpha', 'Beta']) {
      expect(
        within(screen.getByRole('dialog', { name: 'Name' })).getByRole('checkbox', {
          name: new RegExp(`^${name}`),
        }),
      ).toBeChecked()
    }
  })
  it.each([
    { action: 'uncheck' as const, remaining: [gridFacetKey('Beta')] },
    { action: 'clear' as const, remaining: undefined },
  ])('applies $action after a queued facet choice', async ({ action, remaining }) => {
    const initial = createGridState({ filters: { name: [gridFacetKey('Alpha')] } })
    let queued = initial
    render(
      <DataGrid
        {...base}
        mode="remote"
        total={rows.length}
        facets={{
          name: rows.map((row) => ({
            key: gridFacetKey(row.name),
            value: row.name,
            label: row.name,
            count: 1,
          })),
        }}
        state={initial}
        onStateChange={(update) => {
          queued = typeof update === 'function' ? update(queued) : update
        }}
      />,
    )
    const user = userEvent.setup()
    const dialog = within(await openFilter(user, 'Name'))
    await user.click(dialog.getByRole('checkbox', { name: /^Beta/ }))
    await user.click(
      action === 'clear'
        ? dialog.getByRole('button', { name: 'Clear column: Name' })
        : dialog.getByRole('checkbox', { name: /^Alpha/ }),
    )
    expect(queued.filters.name).toEqual(remaining)
  })
  it('keeps column controls available for an empty filter intersection', async () => {
    render(<LocalGrid />)
    const user = userEvent.setup()
    await user.type(screen.getByRole('searchbox'), 'No such row')
    expect(screen.getByText('No matching records')).toBeVisible()
    expect(sortControl('Amount')).toBeVisible()
    const dialog = await openFilter(user, 'Amount')
    expect(dialog).toBeVisible()
    await user.keyboard('{Escape}')
  })
  it('does not process a remote server page as a complete local list', async () => {
    const changed = vi.fn()
    const state = createGridState({
      search: 'not in this page',
      sort: { columnId: 'amount', direction: 'asc' },
      page: 4,
      pageSize: 1,
    })
    render(
      <DataGrid
        {...base}
        mode="remote"
        total={40}
        facets={{ amount: [{ key: gridFacetKey(900), value: 900, label: '900', count: 12 }] }}
        state={state}
        onStateChange={changed}
      />,
    )
    const table = screen.getByRole('table')
    expect(within(table).getByText('Beta')).toBeVisible()
    expect(within(table).getByText('Alpha')).toBeVisible()
    const user = userEvent.setup()
    const dialog = await openFilter(user, 'Amount')
    expect(within(dialog).getByRole('checkbox', { name: /^900/ })).toBeVisible()
    expect(within(dialog).queryByRole('checkbox', { name: /^2/ })).toBeNull()
    await user.click(within(dialog).getByRole('checkbox', { name: /^900/ }))
    expect(changed).toHaveBeenCalledOnce()
    expect(changed.mock.calls[0]![0](state)).toEqual(
      expect.objectContaining({ page: 1, filters: { amount: [gridFacetKey(900)] } }),
    )
  })
  it('keeps the header controls mounted while pending and never fakes an empty body', () => {
    const props: DataGridProps<Row> = {
      ...base,
      rows: [],
      state: createGridState(),
      onStateChange: vi.fn(),
    }
    render(<DataGrid {...props} pending />)
    // The sort control is the control that loosens a constraint that matched
    // nothing, so the header stays mounted in every phase.
    expect(screen.getByRole('table')).toBeVisible()
    expect(sortControl('Amount')).toBeVisible()
    expect(screen.getByRole('status')).toHaveTextContent('Loading')
    expect(screen.queryByText('No records')).toBeNull()
    // No fabricated zero count while the request is in flight.
    expect(screen.queryByText(/0 rows/)).toBeNull()
  })
  it('shows an error with retry while keeping the header reachable', async () => {
    const retry = vi.fn()
    const props: DataGridProps<Row> = {
      ...base,
      rows: [],
      state: createGridState(),
      onStateChange: vi.fn(),
    }
    const { rerender } = render(<DataGrid {...props} errorText="Unavailable" onRetry={retry} />)
    const alert = screen.getByRole('alert')
    const button = screen.getByRole('button', { name: /Try again/i })
    const tableRegion = screen.getByRole('table').closest('.pui-data-table__region')!
    const user = userEvent.setup()
    expect(alert).toHaveTextContent('Unavailable')
    expect(alert).toContainElement(button)
    expect(within(tableRegion as HTMLElement).getByRole('table')).toBeVisible()
    expect(tableRegion).toHaveAttribute('tabindex', '0')

    await user.click(button)
    expect(retry).toHaveBeenCalledOnce()
    rerender(<DataGrid {...props} errorText="Unavailable" onRetry={retry} pending />)
    expect(button).toBeDisabled()
    expect(button).toHaveAttribute('aria-busy', 'true')
    await user.click(button)
    expect(retry).toHaveBeenCalledOnce()

    rerender(<DataGrid {...props} errorText="Unavailable" onRetry={retry} />)
    expect(button).toBeEnabled()
  })
  it('omits empty controls when there is nothing to search or page through', () => {
    render(<DataGrid {...base} rows={[]} state={createGridState()} onStateChange={vi.fn()} />)
    expect(screen.getByRole('status')).toHaveTextContent('No records')
    expect(screen.queryByRole('searchbox')).toBeNull()
    expect(screen.queryByRole('table')).toBeNull()
    expect(screen.queryByRole('combobox')).toBeNull()
  })

  it('keeps a toolbar action and the way back from an empty cursor page', async () => {
    const previous = vi.fn()
    render(
      <DataGrid
        {...base}
        mode="remote"
        total={0}
        rows={[]}
        state={createGridState()}
        onStateChange={vi.fn()}
        toolbarExtras={<button>Refresh</button>}
        pagination={{
          canPrevious: true,
          canNext: false,
          onPrevious: previous,
          onNext: vi.fn(),
          shown: null,
        }}
      />,
    )
    expect(screen.getByRole('button', { name: 'Refresh' })).toBeVisible()
    await userEvent.setup().click(screen.getByRole('button', { name: 'Previous' }))
    expect(previous).toHaveBeenCalledOnce()
  })

  it.each(['loading', 'error', 'noMatch'] as const)(
    'states the %s boundary inside the one design-system table frame',
    (phase) => {
      render(
        <DataGrid
          {...base}
          rows={[]}
          state={createGridState({ search: phase === 'noMatch' ? 'missing' : '' })}
          onStateChange={vi.fn()}
          {...(phase === 'loading' ? { pending: true } : {})}
          {...(phase === 'error' ? { errorText: 'Unavailable', onRetry: vi.fn() } : {})}
        />,
      )
      const boundary = screen.getByRole(phase === 'error' ? 'alert' : 'status')
      expect(boundary.closest('.pui-data-table__region')).not.toBeNull()
      expect(boundary.closest('table')).not.toBeNull()
      expect(header(/Amount/)).toBeVisible()
      expect(screen.queryByText('0–0 of 0')).toBeNull()
      expect(screen.queryByRole('button', { name: 'Next' })).toBeNull()
    },
  )
  it('selects rows and the visible header control through the multiple-selection union', async () => {
    const onToggle = vi.fn()
    const onToggleAll = vi.fn()
    render(
      <DataGrid
        {...base}
        state={createGridState()}
        onStateChange={vi.fn()}
        selection={{
          mode: 'multiple',
          selectedIds: new Set(['b']),
          onToggle,
          onToggleAll,
          headerLabel: 'Select all',
          rowLabel: (row) => row.name,
        }}
      />,
    )
    const user = userEvent.setup()
    const beta = screen.getByRole('checkbox', { name: /^Beta/ })
    expect(beta).toBeChecked()
    await user.click(screen.getByRole('checkbox', { name: /^Alpha/ }))
    expect(onToggle).toHaveBeenCalledWith(expect.objectContaining({ id: 'a' }))
    await user.click(screen.getByRole('checkbox', { name: 'Select all' }))
    expect(onToggleAll).toHaveBeenCalledWith(true, rows)
  })
  it('renders cursor pagination without a page number or a fabricated total', async () => {
    const onNext = vi.fn()
    render(
      <DataGrid
        {...base}
        mode="remote"
        total={null}
        rows={rows.slice(0, 2)}
        state={createGridState()}
        onStateChange={vi.fn()}
        pagination={{
          canPrevious: false,
          canNext: true,
          onPrevious: vi.fn(),
          onNext,
          shown: { from: 1, to: 2 },
        }}
      />,
    )
    expect(screen.getByText('1–2')).toBeVisible()
    expect(screen.queryByText(/Page \d/)).toBeNull()
    await userEvent.setup().click(screen.getByRole('button', { name: /Next/i }))
    expect(onNext).toHaveBeenCalledOnce()
  })
  it('opens a proven cursor page by number and marks the current page', async () => {
    const onPage = vi.fn()
    render(
      <DataGrid
        {...base}
        mode="remote"
        total={1158}
        rows={rows.slice(0, 2)}
        state={createGridState()}
        onStateChange={vi.fn()}
        pagination={{
          canPrevious: false,
          canNext: true,
          onPrevious: vi.fn(),
          onNext: vi.fn(),
          page: 1,
          pageTargets: [1, 2, 3, 4, 5, 6],
          onPage,
          shown: { from: 1, to: 200 },
        }}
      />,
    )
    expect(screen.getByText('1–200 of 1,158')).toBeVisible()
    const pages = screen.getByRole('group', { name: 'Pages' })
    expect(within(pages).getByRole('button', { name: 'Page 1' })).toHaveAttribute(
      'aria-current',
      'page',
    )
    await userEvent.setup().click(within(pages).getByRole('button', { name: 'Page 6' }))
    expect(onPage).toHaveBeenCalledWith(6)
  })
  it('keeps focus on Previous while resolving a missing cursor after a jump', async () => {
    const user = userEvent.setup()
    const onPrevious = vi.fn()
    const grid = (page: number, pending: boolean) => (
      <DataGrid
        {...base}
        mode="remote"
        total={1158}
        rows={rows}
        pending={pending}
        state={createGridState()}
        onStateChange={vi.fn()}
        pagination={{
          canPrevious: !pending,
          canNext: !pending && page < 6,
          onPrevious,
          onNext: vi.fn(),
          page,
          pageTargets: [1, 2, 3, 4, 5, 6],
          onPage: vi.fn(),
          shown: { from: (page - 1) * 200 + 1, to: Math.min(page * 200, 1158) },
        }}
      />
    )
    const view = render(grid(6, false))
    const previous = screen.getByRole('button', { name: 'Previous' })
    await user.click(previous)
    view.rerender(grid(6, true))
    expect(previous).toHaveFocus()
    expect(previous).toHaveAttribute('aria-disabled', 'true')
    await user.keyboard('{Enter}')
    expect(onPrevious).toHaveBeenCalledOnce()
    view.rerender(grid(5, false))
    expect(previous).toHaveFocus()
    expect(previous).toBeEnabled()
  })

  it('does not show page transitions for a single cursor page', () => {
    render(
      <DataGrid
        {...base}
        mode="remote"
        total={31}
        rows={rows.slice(0, 2)}
        state={createGridState()}
        onStateChange={vi.fn()}
        pagination={{
          canPrevious: false,
          canNext: false,
          onPrevious: vi.fn(),
          onNext: vi.fn(),
          page: 1,
          pageTargets: [1],
          shown: { from: 1, to: 31 },
        }}
      />,
    )
    expect(screen.getByText('31 rows')).toBeVisible()
    expect(screen.queryByText(/of 31/)).toBeNull()
    expect(screen.queryByRole('button', { name: 'Previous' })).toBeNull()
    expect(screen.queryByRole('button', { name: 'Next' })).toBeNull()
    expect(screen.queryByRole('group', { name: 'Pages' })).toBeNull()
  })

  it.each([null, 3])('omits inert controls for a short cursor result with total %s', (total) => {
    render(
      <DataGrid
        {...base}
        mode="remote"
        total={total}
        state={createGridState({ pageSize: 50 })}
        onStateChange={vi.fn()}
        pagination={{
          canPrevious: false,
          canNext: false,
          onPrevious: vi.fn(),
          onNext: vi.fn(),
          shown: { from: 1, to: 3 },
        }}
      />,
    )
    expect(screen.getByText(total === null ? '1–3' : '3 rows')).toBeVisible()
    expect(screen.queryByText(/of 3/)).toBeNull()
    expect(screen.queryByRole('combobox')).toBeNull()
    expect(screen.queryByRole('button', { name: /^(Previous|Next)$/ })).toBeNull()
  })

  it('keeps only previously useful controls while waiting for a replacement cursor', () => {
    const grid = (canPrevious: boolean, pending: boolean) => (
      <DataGrid
        {...base}
        mode="remote"
        total={null}
        pending={pending}
        state={createGridState()}
        onStateChange={vi.fn()}
        pagination={{
          canPrevious,
          canNext: false,
          onPrevious: vi.fn(),
          onNext: vi.fn(),
          shown: canPrevious ? { from: 26, to: 28 } : { from: 1, to: 3 },
        }}
      />
    )
    const view = render(grid(false, false))
    view.rerender(grid(false, true))
    expect(screen.queryByRole('button', { name: 'Previous' })).toBeNull()
    view.rerender(grid(true, false))
    const previous = screen.getByRole('button', { name: 'Previous' })
    const size = screen.getByRole('combobox', { name: 'Rows per page' })
    act(() => previous.focus())
    view.rerender(grid(false, true))
    expect(previous).toHaveFocus()
    expect(size).toBeVisible()
    expect(size).toHaveAttribute('aria-disabled', 'true')
  })
  it.each(['next', 'pageSize'] as const)(
    'preserves remote %s focus through a pending transition with retained rows',
    async (focusedControl) => {
      const onNext = vi.fn()
      const props: DataGridProps<Row> = {
        ...base,
        mode: 'remote',
        total: 40,
        state: createGridState(),
        onStateChange: vi.fn(),
        pagination: {
          canPrevious: false,
          canNext: true,
          onPrevious: vi.fn(),
          onNext,
          shown: { from: 1, to: 3 },
        },
      }
      const view = render(<DataGrid {...props} />)
      const control =
        focusedControl === 'next'
          ? screen.getByRole('button', { name: 'Next' })
          : screen.getByRole('combobox', { name: 'Rows per page' })
      act(() => control.focus())
      view.rerender(<DataGrid {...props} pending />)
      expect(control).toHaveFocus()
      expect(control).toHaveAttribute('aria-disabled', 'true')
      expect(within(screen.getByRole('table')).queryByText('Beta')).not.toBeInTheDocument()
      expect(within(screen.getByRole('table')).getByRole('status')).toBeVisible()
      expect(screen.queryByText('1–3 of 40')).toBeNull()
      const user = userEvent.setup()
      await user.keyboard('{Enter}')
      if (focusedControl === 'pageSize') {
        await user.keyboard('5')
        await user.click(control)
        expect(screen.queryByRole('listbox')).toBeNull()
        expect(control).toHaveTextContent('25')
      }
      expect(onNext).not.toHaveBeenCalled()
      expect(props.onStateChange).not.toHaveBeenCalled()
      view.rerender(<DataGrid {...props} />)
      expect(control).toHaveFocus()
      expect(control).not.toHaveAttribute('aria-disabled', 'true')
      if (focusedControl === 'next') {
        await user.keyboard('{Enter}')
        expect(onNext).toHaveBeenCalledOnce()
      }
    },
  )
  it('starts a different page at the top without moving a same-page refresh', () => {
    const pagination = (page: number) => ({
      canPrevious: page > 1,
      canNext: page < 6,
      onPrevious: vi.fn(),
      onNext: vi.fn(),
      page,
      pageTargets: [1, 5, 6],
      onPage: vi.fn(),
      shown: { from: (page - 1) * 25 + 1, to: page * 25 },
    })
    const props: DataGridProps<Row> = {
      ...base,
      mode: 'remote',
      total: 150,
      state: createGridState({ page: 5 }),
      onStateChange: vi.fn(),
      pagination: pagination(5),
    }
    const view = render(<DataGrid {...props} />)
    const region = screen.getByRole('table').closest('.pui-data-table__region') as HTMLElement
    region.scrollTop = 70
    region.scrollLeft = 12

    // Refreshing the rows of the page in view keeps the reader's place.
    view.rerender(
      <DataGrid {...props} rows={rows.map((row) => ({ ...row, name: `${row.name} refreshed` }))} />,
    )
    expect(region.scrollTop).toBe(70)

    view.rerender(
      <DataGrid {...props} rows={rows} state={createGridState()} pagination={pagination(1)} />,
    )
    expect(region.scrollTop).toBe(0)
    expect(region.scrollLeft).toBe(12)
  })

  it('starts the first server facet request before a page exists', async () => {
    const onOpen = vi.fn()
    render(
      <DataGrid
        {...base}
        mode="remote"
        total={40}
        state={createGridState()}
        onStateChange={vi.fn()}
        serverFacets={{
          page: () => undefined,
          onOpen,
          onSearch: vi.fn(),
          onLoadMore: vi.fn(),
        }}
      />,
    )
    const dialog = await openFilter(userEvent.setup(), 'Amount')
    expect(onOpen).toHaveBeenCalledWith('amount')
    expect(within(dialog).getByText('Loading values…')).toBeVisible()
    expect(within(dialog).queryByText('No values')).not.toBeInTheDocument()
  })

  it('keeps blocked rows out of page selection', async () => {
    const onToggleAll = vi.fn()
    render(
      <DataGrid
        {...base}
        state={createGridState()}
        onStateChange={vi.fn()}
        selection={{
          mode: 'multiple',
          headerLabel: 'Select visible',
          rowLabel: (row) => `Select ${row.name}`,
          isSelectable: (row) => row.id !== 'c',
          selectedIds: new Set(['other-page']),
          onToggle: vi.fn(),
          onToggleAll,
        }}
      />,
    )
    await userEvent.setup().click(screen.getByRole('checkbox', { name: 'Select visible' }))
    expect(onToggleAll).toHaveBeenCalledWith(true, rows.slice(0, 2))
    expect(screen.getByRole('checkbox', { name: 'Select Gamma' })).toBeDisabled()
  })

  it('keeps a server facet filter mounted with pending state instead of claiming no values', async () => {
    const onOpen = vi.fn()
    render(
      <DataGrid
        {...base}
        mode="remote"
        total={40}
        rows={rows.slice(0, 1)}
        state={createGridState({ filters: { amount: [gridFacetKey(900)] } })}
        onStateChange={vi.fn()}
        serverFacets={{
          page: (columnId) =>
            columnId === 'amount'
              ? { options: [], hasMore: false, pending: true, error: false }
              : undefined,
          onOpen,
          onSearch: vi.fn(),
          onLoadMore: vi.fn(),
        }}
      />,
    )
    const user = userEvent.setup()
    const dialog = await openFilter(user, 'Amount')
    expect(onOpen).toHaveBeenCalledWith('amount')
    expect(within(dialog).getByText('Loading values…')).toBeVisible()
    expect(within(dialog).queryByText('No values')).toBeNull()
    // The selected value stays removable while the server page is pending.
    expect(within(dialog).getByRole('checkbox', { name: /^900/ })).toBeVisible()
  })
  it('keeps an error and its retry reachable when another request is still pending', () => {
    render(
      <DataGrid
        {...base}
        state={createGridState()}
        onStateChange={vi.fn()}
        pending
        errorText="Unavailable"
        onRetry={vi.fn()}
      />,
    )
    expect(screen.getByRole('alert')).toHaveTextContent('Unavailable')
    expect(screen.getByRole('button', { name: /Try again/i })).toBeVisible()
    expect(screen.queryByText('Loading')).toBeNull()
  })
  it('removes a selected value via the filter chip without changing the global search', async () => {
    render(<LocalGrid />)
    const user = userEvent.setup()
    const dialog = await openFilter(user, 'Amount')
    await user.click(within(dialog).getByRole('checkbox', { name: /^2/ }))
    await user.keyboard('{Escape}')
    expect(within(screen.getByRole('table')).getByText('Alpha')).toBeVisible()
    await user.click(screen.getByRole('button', { name: /Clear column.*Amount/ }))
    expect(within(screen.getByRole('table')).getByText('Beta')).toBeVisible()
    expect(screen.getByRole('searchbox')).toHaveValue('')
  })
  it('preserves disabled model selection and keeps actions out of column controls', async () => {
    const selected = vi.fn()
    render(
      <DataGrid
        {...base}
        state={createGridState()}
        onStateChange={vi.fn()}
        selection={{
          activeRowId: null,
          onActivate: selected,
          isSelectable: (row) => row.id !== 'b',
          headerLabel: 'Selection',
          rowLabel: (row) => row.name,
        }}
        serviceColumns={[
          { id: 'actions', label: 'Actions', cell: () => <button type="button">Inspect</button> },
        ]}
      />,
    )
    await userEvent.setup().click(screen.getByRole('button', { name: /^Beta/ }))
    expect(selected).not.toHaveBeenCalled()
    await userEvent.setup().click(screen.getByRole('button', { name: /^Alpha/ }))
    expect(selected).toHaveBeenCalledOnce()
    const headers = screen.getAllByRole('columnheader')
    expect(within(headers[headers.length - 1]!).queryByRole('button')).toBeNull()
  })
})

describe('DataGrid rendering and dispatch', () => {
  beforeEach(async () => {
    await i18n.changeLanguage('en')
  })

  it('renders a custom cell, a service column and both end alignments', () => {
    render(
      <DataGrid
        {...base}
        columns={[
          {
            id: 'name',
            label: 'Name',
            value: (row) => row.name,
            cell: (row) => <em>{row.name}</em>,
          },
          { id: 'amount', label: 'Amount', value: (row) => row.amount, align: 'end' },
        ]}
        serviceColumns={[
          { id: 'actions', label: 'Actions', align: 'end', cell: () => <a href="#open">Open</a> },
        ]}
        state={createGridState()}
        onStateChange={vi.fn()}
      />,
    )
    const row = within(screen.getByRole('table')).getAllByRole('row')[1]!
    const [nameCell, amountCell, actionCell] = within(row).getAllByRole('cell')
    expect(nameCell?.querySelector('em')).toHaveTextContent('Beta')
    expect(nameCell).not.toHaveAttribute('data-align')
    expect(amountCell).toHaveAttribute('data-align', 'end')
    expect(actionCell).toHaveAttribute('data-align', 'end')
    expect(within(row).getByRole('link', { name: 'Open' })).toBeVisible()
  })

  it('activates the intended row in single mode and toggles it in multiple mode', async () => {
    const onActivate = vi.fn()
    const onToggle = vi.fn()
    const onInspect = vi.fn()
    const actions = [
      {
        id: 'actions',
        label: 'Actions',
        cell: () => (
          <button type="button" onClick={onInspect}>
            Inspect
          </button>
        ),
      },
    ]
    const { rerender } = render(
      <DataGrid
        {...base}
        serviceColumns={actions}
        state={createGridState()}
        onStateChange={vi.fn()}
        selection={{
          activeRowId: 'a',
          onActivate,
          isSelectable: (row) => row.id !== 'c',
          headerLabel: 'Selection',
          rowLabel: (row) => row.name,
        }}
      />,
    )
    const user = userEvent.setup()
    expect(screen.getByRole('button', { name: /^Alpha/ })).toHaveAttribute('aria-pressed', 'true')
    expect(screen.getByRole('button', { name: 'Gamma' })).toHaveAttribute('aria-disabled', 'true')

    await user.click(screen.getByText('Gamma', { exact: true }))
    await user.click(screen.getByRole('button', { name: 'Gamma' }))
    const beta = screen.getByRole('row', { name: /Beta/ })
    await user.click(within(beta).getByRole('button', { name: 'Inspect' }))
    expect(onInspect).toHaveBeenCalledOnce()
    expect(onActivate).not.toHaveBeenCalled()
    await user.click(within(beta).getByText('Beta', { exact: true }))
    expect(onActivate).toHaveBeenCalledOnce()
    expect(onActivate).toHaveBeenCalledWith(expect.objectContaining({ id: 'b' }))
    const betaButton = within(beta).getByRole('button', { name: 'Beta' })
    betaButton.focus()
    await user.keyboard('{Enter}')
    expect(onActivate).toHaveBeenCalledTimes(2)

    rerender(
      <DataGrid
        {...base}
        state={createGridState()}
        onStateChange={vi.fn()}
        selection={{
          mode: 'multiple',
          selectedIds: new Set(['a']),
          onToggle,
          onToggleAll: vi.fn(),
          headerLabel: 'Select all',
          rowLabel: (row) => row.name,
        }}
      />,
    )
    await user.click(screen.getByText('Beta', { exact: true }))
    expect(onToggle).toHaveBeenCalledOnce()
    await user.click(screen.getByRole('checkbox', { name: /^Beta/ }))
    expect(onToggle).toHaveBeenCalledTimes(2)
    expect(onToggle).toHaveBeenCalledWith(expect.objectContaining({ id: 'b' }))
    expect(screen.getByRole('checkbox', { name: 'Select all' })).toBePartiallyChecked()
  })

  it('moves the local page and page size through the reducer', async () => {
    render(<LocalGrid />)
    const user = userEvent.setup()
    expect(screen.getByText('Row 1 of 3')).toBeVisible()
    await user.click(screen.getByRole('button', { name: 'Next' }))
    expect(screen.getByText('Row 2 of 3')).toBeVisible()
    const size = screen.getByRole('combobox', { name: 'Rows per page' })
    await chooseOption(user, size, '50')
    expect(size).toHaveFocus()
    expect(screen.getByText('3 rows')).toBeVisible()
    expect(screen.queryByText(/of 3/)).toBeNull()
    expect(screen.queryByRole('button', { name: /^(Previous|Next)$/ })).toBeNull()
    await chooseOption(user, size, '1')
    expect(screen.getByText('Row 1 of 3')).toBeVisible()
    expect(screen.getByRole('button', { name: 'Next' })).toBeVisible()
  })

  it('dispatches a remote page-size change and honours caller labels and extras', async () => {
    const changed = vi.fn()
    render(
      <DataGrid
        {...base}
        mode="remote"
        total={40}
        state={createGridState()}
        onStateChange={changed}
        toolbarExtras={<span>Quick filters</span>}
        pageSizeOptions={[10, 20]}
        pagination={{
          canPrevious: false,
          canNext: true,
          onPrevious: vi.fn(),
          onNext: vi.fn(),
          shown: { from: 1, to: 3 },
        }}
      />,
    )
    const search = screen.getByRole('searchbox', { name: 'Find a record' })
    expect(search).toHaveAttribute('placeholder', 'Find a record')
    expect(screen.getByText('Quick filters')).toBeVisible()
    await chooseOption(
      userEvent.setup(),
      screen.getByRole('combobox', { name: 'Rows per page' }),
      '20',
    )
    expect(changed).toHaveBeenCalledOnce()
    expect(changed.mock.calls[0]![0](createGridState())).toEqual(
      expect.objectContaining({ pageSize: 20, page: 1 }),
    )
  })

  it('offers a separate reset only when it clears more than one column', async () => {
    render(<LocalGrid />)
    const user = userEvent.setup()
    const dialog = await openFilter(user, 'Amount')
    await user.click(within(dialog).getByRole('checkbox', { name: /^2/ }))
    await user.keyboard('{Escape}')
    expect(screen.getByRole('button', { name: /Clear column.*Amount/ })).toBeVisible()
    expect(screen.queryByRole('button', { name: 'Clear filters' })).toBeNull()
    const names = await openFilter(user, 'Name')
    await user.click(within(names).getByRole('checkbox', { name: /^Alpha/ }))
    await user.keyboard('{Escape}')
    await user.click(screen.getByRole('button', { name: 'Clear filters' }))
    expect(screen.queryByRole('button', { name: /Clear column/ })).toBeNull()
    expect(within(screen.getByRole('table')).getByText('Beta')).toBeVisible()
  })

  it('cycles the sort and clears one column filter from its own controls', async () => {
    render(<LocalGrid />)
    const user = userEvent.setup()

    await user.click(sortControl('Amount'))
    expect(header(/Amount/)).toHaveAttribute('aria-sort', 'ascending')
    await user.click(sortControl('Amount'))
    expect(header(/Amount/)).toHaveAttribute('aria-sort', 'descending')
    await user.click(sortControl('Amount'))
    expect(header(/Amount/)).not.toHaveAttribute('aria-sort')

    const dialog = await openFilter(user, 'Amount')
    await user.click(within(dialog).getByRole('checkbox', { name: /^2/ }))
    await user.keyboard('{Escape}')
    expect(filterControl('Amount')).toHaveAccessibleName('Values in Amount (1)')
    const reopened = await openFilter(user, 'Amount')
    await user.click(within(reopened).getByRole('button', { name: /Clear column/ }))
    expect(filterControl('Amount')).toHaveAccessibleName('Values in Amount')
    expect(screen.queryByRole('button', { name: /Clear column/ })).toBeNull()
  })

  it('narrows a local facet list by the typed value and reports no matches', async () => {
    render(<LocalGrid />)
    const user = userEvent.setup()
    const dialog = await openFilter(user, 'Name')
    const filterSearch = within(dialog).getByRole('searchbox', { name: 'Search values' })
    await user.type(filterSearch, 'bet')
    expect(filterSearch).toHaveValue('bet')
    expect(within(dialog).getByRole('checkbox', { name: /^Beta/ })).toBeVisible()
    expect(within(dialog).queryByRole('checkbox', { name: /^Alpha/ })).toBeNull()
    await user.clear(filterSearch)
    await user.type(filterSearch, 'zzz')
    expect(within(dialog).getByText('No values')).toBeVisible()
  })

  it('matches the NULL bucket by its displayed label in a local facet list', async () => {
    render(<LocalGrid />)
    const user = userEvent.setup()
    const dialog = await openFilter(user, 'Amount')
    await user.type(within(dialog).getByRole('searchbox', { name: 'Search values' }), '∅')
    expect(within(dialog).getByRole('checkbox', { name: /^∅/ })).toBeVisible()
    expect(within(dialog).queryByRole('checkbox', { name: /^2/ })).toBeNull()
  })

  it('drives a server facet filter through search, load more, failure and pending', async () => {
    const onSearch = vi.fn()
    const onLoadMore = vi.fn()
    let page = {
      options: [{ key: gridFacetKey(900), value: 900, label: '900', count: 4 }],
      hasMore: true,
      pending: false,
      error: false,
    }
    const serverFacets = { page: () => page, onOpen: vi.fn(), onSearch, onLoadMore }
    const props = {
      ...base,
      mode: 'remote' as const,
      total: 40,
      rows: rows.slice(0, 1),
      state: createGridState({ filters: { amount: [gridFacetKey(null)] } }),
      onStateChange: vi.fn(),
      serverFacets,
    }
    const view = render(<DataGrid {...props} />)
    const user = userEvent.setup()
    let dialog = await openFilter(user, 'Amount')
    const menuSearch = within(dialog).getByRole('searchbox', { name: 'Search values' })
    await user.type(menuSearch, '9')
    expect(onSearch).toHaveBeenCalledWith('amount', '9')
    // A selected value the server page did not return stays visible.
    expect(within(dialog).getByRole('checkbox', { name: /^∅/ })).toBeVisible()

    await user.click(within(dialog).getByRole('button', { name: 'Load more values' }))
    expect(onLoadMore).toHaveBeenCalledWith('amount')
    expect(dialog).toBeVisible()

    page = { options: [], hasMore: true, pending: true, error: false }
    view.rerender(<DataGrid {...props} />)
    dialog = screen.getByRole('dialog', { name: 'Amount' })
    expect(within(dialog).getByText('Loading values…')).toBeVisible()
    expect(within(dialog).getByRole('button', { name: 'Load more values' })).toBeDisabled()

    page = { options: [], hasMore: false, pending: false, error: true }
    view.rerender(<DataGrid {...props} state={createGridState()} />)
    dialog = screen.getByRole('dialog', { name: 'Amount' })
    expect(within(dialog).getByText('Values unavailable')).toBeVisible()
    expect(within(dialog).queryByText('No values')).toBeNull()

    page = {
      options: [{ key: gridFacetKey(900), value: 900, label: '900', count: 4 }],
      hasMore: false,
      pending: false,
      error: true,
    }
    view.rerender(<DataGrid {...props} state={createGridState()} />)
    dialog = screen.getByRole('dialog', { name: 'Amount' })
    expect(within(dialog).queryByText('Values unavailable')).toBeNull()
    expect(within(dialog).getByRole('checkbox', { name: /^900/ })).toBeVisible()
  })

  it('keeps a closed column trigger focused after Escape', async () => {
    render(<LocalGrid />)
    const user = userEvent.setup()
    const trigger = filterControl('Name')
    trigger.focus()
    await user.keyboard('{Enter}')
    expect(screen.getByRole('dialog', { name: 'Name' })).toBeVisible()
    await user.keyboard('{Escape}')
    expect(screen.queryByRole('dialog')).toBeNull()
    expect(trigger).toHaveFocus()
  })
})

function ColumnGrid({
  initial = DEFAULT_TABLE_COLUMN_PREFERENCES,
  onChange,
}: {
  initial?: TableColumnPreferences
  onChange?: (next: TableColumnPreferences) => void
}) {
  const grid = useDataGridState({ pageSize: 1 })
  const [preferences, setPreferences] = useState(initial)
  return (
    <DataGrid
      {...base}
      state={grid.state}
      onStateChange={grid.setState}
      pageSizeOptions={[1, 25, 50]}
      columnPreferences={preferences}
      onColumnPreferencesChange={(next) => {
        setPreferences(next)
        onChange?.(next)
      }}
    />
  )
}

describe('DataGrid column settings', () => {
  beforeEach(async () => {
    await i18n.changeLanguage('en')
  })

  it('hides and shows columns while keeping the first column available', async () => {
    const onChange = vi.fn()
    render(<ColumnGrid onChange={onChange} />)
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: 'Columns' }))
    const dialog = screen.getByRole('dialog', { name: 'Columns' })
    const name = within(dialog).getByRole('checkbox', { name: 'Show Name column' })
    expect(name).toBeChecked()
    expect(name).toBeDisabled()

    const amount = within(dialog).getByRole('checkbox', { name: 'Show Amount column' })
    expect(amount).toBeChecked()
    await user.click(amount)
    expect(screen.queryByRole('columnheader', { name: /Amount/ })).toBeNull()
    expect(onChange).toHaveBeenLastCalledWith(expect.objectContaining({ hidden: ['amount'] }))
    expect(within(dialog).getByRole('checkbox', { name: 'Show Amount column' })).not.toBeChecked()

    await user.click(within(dialog).getByRole('checkbox', { name: 'Show Amount column' }))
    expect(screen.getByRole('columnheader', { name: /Amount/ })).toBeVisible()
  })

  it('resizes, reorders and pins columns in both the header and the rows', async () => {
    render(<ColumnGrid />)
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: 'Columns' }))
    const dialog = screen.getByRole('dialog', { name: 'Columns' })
    const widthInput = within(dialog).getByRole('spinbutton', {
      name: 'Width of Amount column',
    })
    await user.clear(widthInput)
    await user.type(widthInput, '240')
    const table = screen.getByRole('table')
    const widths = [...table.querySelectorAll('col')].map((col) => col.getAttribute('style'))
    expect(widths).toEqual(['width: 160px;', 'width: 240px;'])

    await user.click(within(dialog).getByRole('button', { name: 'Move Amount column earlier' }))
    const headerCells = within(table).getAllByRole('columnheader')
    expect(headerCells[0]).toHaveAccessibleName(/Amount/)
    expect(headerCells[1]).toHaveAccessibleName(/Name/)
    const firstRow = within(table).getAllByRole('row')[1]!
    const cells = within(firstRow).getAllByRole('cell')
    expect(cells[0]).toHaveTextContent('10')
    expect(cells[1]).toHaveTextContent('Beta')

    await user.click(within(dialog).getByRole('button', { name: 'Pin Amount column' }))
    await user.click(within(dialog).getByRole('button', { name: 'Pin Name column' }))
    const pinnedHeaders = within(table).getAllByRole('columnheader')
    expect(pinnedHeaders[0]).toHaveAttribute('data-pinned')
    expect(pinnedHeaders[1]).toHaveAttribute('data-pinned')
    expect(pinnedHeaders[0]).toHaveStyle('--pui-pin-offset: 0px')
    expect(pinnedHeaders[1]).toHaveStyle('--pui-pin-offset: 240px')
    const pinnedCells = within(firstRow).getAllByRole('cell')
    expect(pinnedCells[0]).toHaveAttribute('data-pinned')
    expect(pinnedCells[1]).toHaveAttribute('data-pinned')
    expect(within(dialog).getByRole('button', { name: 'Unpin Amount column' })).toHaveAttribute(
      'aria-pressed',
      'true',
    )

    await user.click(within(dialog).getByRole('button', { name: 'Unpin Amount column' }))
    const [name, amount] = within(table).getAllByRole('columnheader')
    expect(name).toHaveAccessibleName(/Name/)
    expect(name).toHaveStyle('--pui-pin-offset: 0px')
    expect(amount).toHaveAccessibleName(/Amount/)
    expect(amount).not.toHaveAttribute('data-pinned')
  })

  it('keeps search, paging, sorting and reset working with changed columns', async () => {
    const onChange = vi.fn()
    render(
      <ColumnGrid
        initial={{
          hidden: ['amount'],
          order: ['amount', 'name'],
          widths: { name: 200 },
          pinned: ['name'],
        }}
        onChange={onChange}
      />,
    )
    const user = userEvent.setup()
    expect(screen.queryByRole('columnheader', { name: /Amount/ })).toBeNull()
    expect(header(/Name/)).toHaveAttribute('data-pinned')

    const search = screen.getByRole('searchbox')
    await user.type(search, 'Gamma')
    expect(screen.getByRole('table')).toHaveTextContent('Gamma')
    expect(screen.getByRole('table')).not.toHaveTextContent('Beta')
    await user.clear(search)

    await user.click(screen.getByRole('button', { name: 'Next' }))
    expect(within(screen.getByRole('table')).getByText('Alpha')).toBeVisible()
    await user.click(sortControl('Name'))
    expect(header(/Name/)).toHaveAttribute('aria-sort', 'ascending')
    expect(within(screen.getByRole('table')).getByText('Alpha')).toBeVisible()

    await user.click(screen.getByRole('button', { name: 'Columns' }))
    const dialog = screen.getByRole('dialog', { name: 'Columns' })
    await user.click(within(dialog).getByRole('button', { name: 'Reset columns' }))
    expect(onChange).toHaveBeenLastCalledWith({
      hidden: [],
      order: ['name', 'amount'],
      widths: {},
      pinned: [],
    })
    expect(screen.getByRole('columnheader', { name: /Amount/ })).toBeVisible()
  })
})
