import { render, screen } from '@testing-library/react'
import { beforeEach, describe, expect, it, vi } from 'vitest'

import i18n from '@/shared/i18n'

import { DocumentsFilterNotice } from './DocumentsFilterNotice'

function renderNotice(overrides: Partial<Parameters<typeof DocumentsFilterNotice>[0]> = {}) {
  return render(
    <DocumentsFilterNotice
      bucket="vectorgap"
      canWrite
      onClear={vi.fn()}
      onSelectReprocessable={vi.fn()}
      reprocessableCount={0}
      hasRows
      emptyText={null}
      {...overrides}
    />,
  )
}

describe('DocumentsFilterNotice', () => {
  beforeEach(async () => {
    await i18n.changeLanguage('en')
  })

  it('explains the vector gap and offers to select the reprocessable documents', () => {
    const onSelectReprocessable = vi.fn()
    renderNotice({ reprocessableCount: 2, onSelectReprocessable })

    expect(screen.getByText('Documents missing their semantic index')).toBeInTheDocument()
    expect(screen.getByText(/Semantic search requires reprocessing/)).toBeInTheDocument()

    screen.getByRole('button', { name: 'Select 2 to reprocess' }).click()
    expect(onSelectReprocessable).toHaveBeenCalledTimes(1)
  })

  it('does not describe previous results or offer to select them before the page is known', () => {
    renderNotice({ reprocessableCount: 2, hasRows: false })

    expect(screen.getByText('Documents missing their semantic index')).toBeInTheDocument()
    expect(screen.queryByText(/Semantic search requires reprocessing/)).not.toBeInTheDocument()
    expect(screen.queryByRole('button', { name: /Select .* to reprocess/ })).not.toBeInTheDocument()
  })

  it('explains the graph gap and says when nothing on the page can be reprocessed', () => {
    renderNotice({ bucket: 'graphgap' })

    expect(screen.getByText('Documents with incomplete graph coverage')).toBeInTheDocument()
    expect(
      screen.getByText('No document on this page can be reprocessed right now.'),
    ).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: /Select .* to reprocess/ })).not.toBeInTheDocument()
  })

  it('explains a healthy complete-graph filter without a reprocess action', () => {
    renderNotice({ bucket: 'graphready', reprocessableCount: 4 })

    expect(screen.getByText('Documents with fact relationships')).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: /Select .* to reprocess/ })).not.toBeInTheDocument()
  })

  it('lets a read-only reader clear the scope without offering reprocessing', () => {
    const onClear = vi.fn()
    renderNotice({ canWrite: false, reprocessableCount: 2, onClear })

    expect(screen.getByText('Documents missing their semantic index')).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: /Select .* to reprocess/ })).not.toBeInTheDocument()
    screen.getByRole('button', { name: 'Clear indexing filter' }).click()
    expect(onClear).toHaveBeenCalledOnce()
  })
})
