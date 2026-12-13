import { render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import i18n from 'i18next'
import { useState, type ComponentProps } from 'react'
import { beforeEach, describe, expect, it, vi } from 'vitest'

import type { AssistantSession } from '@/shared/types'

import { SessionRail } from './SessionRail'

const defaultProps = {
  activeId: null,
  canManage: true,
  disabled: false,
  error: false,
  loading: false,
  locale: 'ru',
  onDelete: vi.fn(),
  onOpenChange: vi.fn(),
  onRename: vi.fn(),
  onRetry: vi.fn(),
  onSearchChange: vi.fn(),
  onSelect: vi.fn(),
  open: true,
  search: '',
  sessions: [],
} satisfies ComponentProps<typeof SessionRail>

const session: AssistantSession = {
  id: 'session-1',
  libraryId: 'library-1',
  title: 'Reference session',
  turnCount: 1,
  updatedAt: '2026-08-11T10:00:00Z',
}

function ControlledHistory({ sessions }: Readonly<{ sessions: AssistantSession[] }>) {
  const [open, setOpen] = useState(false)
  return (
    <>
      <button type="button" onClick={() => setOpen(true)}>
        Открыть историю
      </button>
      <SessionRail {...defaultProps} open={open} onOpenChange={setOpen} sessions={sessions} />
    </>
  )
}

describe('SessionRail', () => {
  beforeEach(async () => {
    vi.clearAllMocks()
    await i18n.changeLanguage('ru')
    i18n.addResource(
      'ru',
      'translation',
      'assistant.sessionActionsDisabled',
      'Дождитесь завершения ответа или текущего действия с сессией.',
    )
  })

  it('renders an empty session list as a stacked state with a next-step hint', () => {
    const { baseElement } = render(<SessionRail {...defaultProps} />)

    expect(baseElement.querySelector('.state-card--stacked .lucide-inbox')).not.toBeNull()
    expect(screen.getByText('Задайте вопрос, чтобы начать диалог.')).toBeInTheDocument()
  })

  it('explains how to recover when the session search has no matches', () => {
    render(
      <SessionRail
        {...defaultProps}
        search="missing"
        sessions={[
          {
            id: 'session-1',
            libraryId: 'library-1',
            title: 'Reference session',
            turnCount: 1,
            updatedAt: '2026-08-11T10:00:00Z',
          },
        ]}
      />,
    )

    expect(screen.getByText('Попробуйте изменить запрос.')).toBeInTheDocument()
  })

  it('associates disabled session rows with a visible explanation', () => {
    render(
      <SessionRail
        {...defaultProps}
        disabled
        sessions={[
          {
            id: 'session-1',
            libraryId: 'library-1',
            title: 'Reference session',
            turnCount: 1,
            updatedAt: '2026-08-11T10:00:00Z',
          },
        ]}
      />,
    )

    const explanation = screen.getByText(
      'Дождитесь завершения ответа или текущего действия с сессией.',
    )
    const row = screen.getByText('Reference session').closest('button')

    expect(explanation.id).toMatch(/session-actions-disabled$/)
    expect(row).not.toBeNull()
    expect(row?.getAttribute('aria-describedby')?.split(' ')).toContain(explanation.id)
    expect(row).not.toHaveAttribute('title')
  })

  it('cancels an inline rename before Escape closes History and restores its trigger', async () => {
    const user = userEvent.setup()
    render(<ControlledHistory sessions={[session]} />)

    const opener = screen.getByRole('button', { name: 'Открыть историю' })
    await user.click(opener)
    const drawer = screen.getByRole('dialog', { name: 'История' })
    await user.click(within(drawer).getByRole('button', { name: 'Переименовать' }))
    const input = within(drawer).getByRole('textbox', { name: 'Переименовать' })
    expect(input).toHaveFocus()

    await user.keyboard('{Escape}')

    expect(drawer).toBeInTheDocument()
    expect(within(drawer).queryByRole('textbox', { name: 'Переименовать' })).not.toBeInTheDocument()
    expect(within(drawer).getByRole('button', { name: 'Переименовать' })).toHaveFocus()

    await user.keyboard('{Escape}')

    await waitFor(() =>
      expect(screen.queryByRole('dialog', { name: 'История' })).not.toBeInTheDocument(),
    )
    await waitFor(() => expect(opener).toHaveFocus())
  })

  it('discards an unfinished rename when History closes', async () => {
    const user = userEvent.setup()
    render(<ControlledHistory sessions={[session]} />)

    const opener = screen.getByRole('button', { name: 'Открыть историю' })
    await user.click(opener)
    const history = screen.getByRole('dialog', { name: 'История' })
    await user.click(within(history).getByRole('button', { name: 'Переименовать' }))
    await user.type(within(history).getByRole('textbox', { name: 'Переименовать' }), ' draft')
    await user.click(within(history).getByRole('button', { name: 'Закрыть' }))
    await waitFor(() => expect(opener).toHaveFocus())
    await user.click(opener)

    const reopened = screen.getByRole('dialog', { name: 'История' })
    expect(within(reopened).queryByRole('textbox', { name: 'Переименовать' })).toBeNull()
    expect(within(reopened).getByRole('button', { name: session.title })).toBeVisible()
    expect(defaultProps.onRename).not.toHaveBeenCalled()
    await user.keyboard('{Escape}')
    await waitFor(() => expect(opener).toHaveFocus())
  })

  it('only saves a changed title once and returns to the row', async () => {
    const user = userEvent.setup()
    render(<SessionRail {...defaultProps} activeId={session.id} sessions={[session]} />)
    expect(screen.getByRole('button', { name: session.title })).toHaveAttribute(
      'aria-current',
      'true',
    )
    const rename = () => screen.getByRole('button', { name: 'Переименовать' })
    await user.click(rename())
    const input = screen.getByRole('textbox', { name: 'Переименовать' })
    const save = screen.getByRole('button', { name: 'Сохранить' })
    expect(save).toBeDisabled()
    await user.clear(input)
    await user.type(input, '   {Enter}')
    expect(save).toBeDisabled()
    expect(defaultProps.onRename).not.toHaveBeenCalled()
    await user.type(input, 'Документация  ')
    await user.click(save)
    expect(defaultProps.onRename).toHaveBeenCalledExactlyOnceWith(session.id, 'Документация')
    expect(rename()).toHaveFocus()
  })

  it('shows a refresh failure with cached history and omits editor actions for viewers', async () => {
    const user = userEvent.setup()
    render(<SessionRail {...defaultProps} error canManage={false} sessions={[session]} />)
    expect(screen.getByRole('button', { name: session.title })).toBeVisible()
    expect(screen.queryByRole('button', { name: 'Переименовать' })).toBeNull()
    expect(screen.queryByRole('button', { name: 'Удалить' })).toBeNull()
    await user.click(screen.getByRole('button', { name: 'Повторить' }))
    expect(defaultProps.onRetry).toHaveBeenCalledOnce()
  })
})
