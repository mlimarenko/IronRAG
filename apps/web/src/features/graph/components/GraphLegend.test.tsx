import { render, screen } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { useState } from 'react'
import { describe, expect, it } from 'vitest'
import type { GraphNode, GraphNodeType } from '@/shared/types'
import { EMPTY_LEGEND_FILTER, buildTypeLegend, type LegendFilter } from '../model/typeLegend'
import { GraphLegend } from './GraphLegend'

function node(id: string, type: GraphNodeType, subType?: string): GraphNode {
  return { id, label: id, type, properties: {}, edgeCount: 0, ...(subType ? { subType } : {}) }
}

const legend = buildTypeLegend([
  node('alice', 'person', 'engineer'),
  node('bob', 'person', 'engineer'),
  node('carol', 'person', 'manager'),
  node('acme', 'organization'),
])

function LegendHarness() {
  const [filter, setFilter] = useState<LegendFilter>(EMPTY_LEGEND_FILTER)
  return (
    <GraphLegend
      legend={legend}
      filter={filter}
      onFilterChange={setFilter}
      onShowAll={() => setFilter(EMPTY_LEGEND_FILTER)}
    />
  )
}

function typeButton(name: RegExp) {
  return screen.getByRole('button', { name })
}

describe('GraphLegend', () => {
  it('collapses and expands subtype groups without changing filters', async () => {
    const user = userEvent.setup()
    render(<LegendHarness />)
    await user.click(typeButton(/^Collapse Person subtypes$/))
    expect(screen.queryByRole('button', { name: /^Engineer/ })).not.toBeInTheDocument()
    await user.click(typeButton(/^Expand Person subtypes$/))
    expect(typeButton(/^Engineer/)).toHaveAttribute('aria-pressed', 'true')
  })

  it('applies the clicked visibility to a shift range of sibling subtypes', async () => {
    const user = userEvent.setup()
    render(<LegendHarness />)
    await user.click(typeButton(/^Engineer/))
    await user.keyboard('{Shift>}')
    await user.click(typeButton(/^Manager/))
    await user.keyboard('{/Shift}')
    expect(typeButton(/^Engineer/)).toHaveAttribute('aria-pressed', 'false')
    expect(typeButton(/^Manager/)).toHaveAttribute('aria-pressed', 'false')
    expect(typeButton(/^Organization/)).toHaveAttribute('aria-pressed', 'true')
  })

  it('hides a type with its sub-types on a plain click', async () => {
    const user = userEvent.setup()
    render(<LegendHarness />)

    await user.click(typeButton(/^Person/))

    expect(typeButton(/^Person/)).toHaveAttribute('aria-pressed', 'false')
    expect(screen.queryByRole('button', { name: /Engineer/ })).not.toBeInTheDocument()
    expect(typeButton(/^Organization/)).toHaveAttribute('aria-pressed', 'true')
  })

  it('hides only the clicked sub-type', async () => {
    const user = userEvent.setup()
    render(<LegendHarness />)

    await user.click(typeButton(/^Engineer/))

    expect(typeButton(/^Engineer/)).toHaveAttribute('aria-pressed', 'false')
    expect(typeButton(/^Manager/)).toHaveAttribute('aria-pressed', 'true')
    expect(typeButton(/^Person/)).toHaveAttribute('aria-pressed', 'true')
  })

  it('shows only the clicked type while Ctrl is held, and everything on a repeat', async () => {
    const user = userEvent.setup()
    render(<LegendHarness />)

    await user.keyboard('{Control>}')
    await user.click(typeButton(/^Organization/))
    await user.keyboard('{/Control}')

    expect(typeButton(/^Organization/)).toHaveAttribute('aria-pressed', 'true')
    expect(typeButton(/^Person/)).toHaveAttribute('aria-pressed', 'false')

    await user.keyboard('{Control>}')
    await user.click(typeButton(/^Organization/))
    await user.keyboard('{/Control}')

    expect(typeButton(/^Person/)).toHaveAttribute('aria-pressed', 'true')
  })

  it('shows only the clicked sub-type while ⌘ is held', async () => {
    const user = userEvent.setup()
    render(<LegendHarness />)

    await user.keyboard('{Meta>}')
    await user.click(typeButton(/^Manager/))
    await user.keyboard('{/Meta}')

    expect(typeButton(/^Manager/)).toHaveAttribute('aria-pressed', 'true')
    expect(typeButton(/^Engineer/)).toHaveAttribute('aria-pressed', 'false')
    expect(typeButton(/^Organization/)).toHaveAttribute('aria-pressed', 'false')
  })

  it('switches between a subtype, its whole type and all types without modifiers', async () => {
    const user = userEvent.setup()
    render(<LegendHarness />)
    const whole = typeButton(/^Only: Person$/)
    const manager = typeButton(/^Only: Person, Manager$/)
    await user.click(manager)
    expect(manager).toHaveAttribute('aria-pressed', 'true')
    expect(whole).toHaveAttribute('aria-pressed', 'false')
    expect(typeButton(/^Engineer/)).toHaveAttribute('aria-pressed', 'false')
    await user.click(whole)
    expect(whole).toHaveAttribute('aria-pressed', 'true')
    expect(typeButton(/^Engineer/)).toHaveAttribute('aria-pressed', 'true')
    expect(typeButton(/^Organization/)).toHaveAttribute('aria-pressed', 'false')
    await user.keyboard('{Enter}')
    expect(whole).toHaveFocus()
    expect(whole).toHaveAttribute('aria-pressed', 'false')
    expect(typeButton(/^Organization/)).toHaveAttribute('aria-pressed', 'true')
    expect(screen.queryByRole('button', { name: 'Reset' })).not.toBeInTheDocument()
  })
})
