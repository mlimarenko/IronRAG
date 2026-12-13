import { render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { describe, expect, it } from 'vitest'

import { Tooltip } from './Tooltip'
import { IconButton } from './ui'

describe('Shared tooltip', () => {
  it('names the trigger through a custom hint on keyboard focus and closes on Escape', async () => {
    const user = userEvent.setup()
    render(
      <Tooltip content="Pause the selected job">
        <button type="button">Pause</button>
      </Tooltip>,
    )
    const trigger = screen.getByRole('button', { name: 'Pause' })
    expect(trigger).not.toHaveAttribute('title')

    await user.tab()
    expect(trigger).toHaveFocus()
    const hint = await screen.findByRole('tooltip')
    expect(hint).toHaveTextContent('Pause the selected job')
    expect(trigger).toHaveAttribute('aria-describedby', hint.id)

    await user.keyboard('{Escape}')
    await waitFor(() => expect(screen.queryByRole('tooltip')).not.toBeInTheDocument())
    expect(trigger).toHaveFocus()
  })

  it('opens from the pointer as well as the keyboard', async () => {
    const user = userEvent.setup()
    render(
      <Tooltip content="Pause the selected job">
        <button type="button">Pause</button>
      </Tooltip>,
    )
    await user.hover(screen.getByRole('button', { name: 'Pause' }))
    expect(await screen.findByRole('tooltip')).toHaveTextContent('Pause the selected job')
  })

  it('leaves the trigger untouched when the hint is suppressed', async () => {
    const user = userEvent.setup()
    render(
      <Tooltip content="Pause the selected job" disabled>
        <button type="button">Pause</button>
      </Tooltip>,
    )
    const trigger = screen.getByRole('button', { name: 'Pause' })
    await user.hover(trigger)
    await user.tab()
    expect(trigger).toHaveFocus()
    expect(screen.queryByRole('tooltip')).not.toBeInTheDocument()
  })

  it('keeps IconButton aria-label while its custom title becomes the hint', async () => {
    const user = userEvent.setup()
    render(
      <IconButton label="Pause" title="Pause the selected job">
        Pause
      </IconButton>,
    )
    const trigger = screen.getByRole('button', { name: 'Pause' })
    expect(trigger).not.toHaveAttribute('title')

    await user.tab()
    expect(await screen.findByRole('tooltip')).toHaveTextContent('Pause the selected job')
  })
})
