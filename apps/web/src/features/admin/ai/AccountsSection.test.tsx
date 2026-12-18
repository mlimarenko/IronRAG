import { act, cleanup, render, screen } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import i18n from '@/shared/i18n'
import type { AIProvider } from '@/shared/types'
import { AccountsSection } from './AccountsSection'

vi.mock('./api', () => {
  const mutation = { isPending: false, mutateAsync: vi.fn() }
  return {
    useAiAdminMutations: () => ({
      accountCreate: mutation,
      accountUpdate: mutation,
      accountDelete: mutation,
    }),
    useAccountDetail: () => ({
      data: undefined,
      isPending: false,
      isFetching: false,
      isError: false,
      refetch: vi.fn(),
    }),
  }
})

function makeProvider(
  id: string,
  displayName: string,
  lifecycleState: AIProvider['lifecycleState'],
): AIProvider {
  return {
    id,
    displayName,
    kind: id,
    apiStyle: 'chat-completions',
    lifecycleState,
    defaultBaseUrl: 'https://provider.example/v1',
    apiKeyRequired: true,
    baseUrlRequired: false,
    credentialPolicy: {
      apiKeyRequired: true,
      baseUrlRequired: false,
      baseUrlMode: 'fixed',
      validationMode: 'model_list',
    },
    baseUrlPolicy: {
      allowOverride: false,
      requireHttps: true,
      allowPrivateNetwork: false,
      trimSuffixes: [],
    },
    modelDiscovery: { mode: 'credential', paths: [] },
    capabilities: {},
    runtime: {},
    uiHints: {},
    purposeGaps: [],
    modelCount: 1,
    credentialCount: 0,
  }
}

describe('AccountsSection', () => {
  beforeEach(async () => {
    await act(async () => {
      await i18n.changeLanguage('en')
    })
  })

  afterEach(async () => {
    cleanup()
    await act(async () => {
      await i18n.changeLanguage('en')
    })
  })

  it('allows active and preview providers in add account modal and hides deprecated or disabled', async () => {
    const user = userEvent.setup()
    render(
      <AccountsSection
        selectedScope="instance"
        scopeContext={{}}
        accounts={[]}
        providers={[
          makeProvider('openai', 'OpenAI', 'active'),
          makeProvider('typesafe', 'TypeSafe Jev', 'preview'),
          makeProvider('legacy', 'Legacy Provider', 'deprecated'),
          makeProvider('off', 'Disabled Provider', 'disabled'),
        ]}
      />,
    )

    await user.click(screen.getByRole('button', { name: 'Add account' }))
    await user.click(screen.getByRole('combobox', { name: /Provider/ }))

    expect(screen.getByRole('option', { name: 'OpenAI' })).toBeInTheDocument()
    expect(screen.getByRole('option', { name: 'TypeSafe Jev (Preview)' })).toBeInTheDocument()
    expect(screen.queryByRole('option', { name: /Legacy Provider/ })).toBeNull()
    expect(screen.queryByRole('option', { name: /Disabled Provider/ })).toBeNull()
  })
})
