import { render, screen, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { beforeEach, describe, expect, it, vi } from 'vitest'

import i18n from '@/shared/i18n'
import { chooseOption } from '@/shared/test/chooseOption'
import type { AIAccount, AIProvider } from '@/shared/types'
import type { AdminModelOption } from '../model/aiAdapter'
import { AiWizard } from './AiWizard'

const mocks = vi.hoisted(() => ({
  accountCreate: {
    isPending: false,
    mutateAsync: vi.fn(),
  },
  bindingCreate: {
    isPending: false,
    mutateAsync: vi.fn(),
  },
}))

vi.mock('./api', () => ({
  useAiAdminMutations: () => mocks,
}))
vi.mock('@/shared/contexts/app-context', () => ({
  useApp: () => ({ activeWorkspace: null, activeLibrary: null }),
}))

const provider: AIProvider = {
  id: 'provider-1',
  displayName: 'Provider One',
  purposeGaps: [],
  kind: 'openai-compatible',
  apiStyle: 'chat-completions',
  lifecycleState: 'active',
  defaultBaseUrl: 'https://provider.example/v1',
  apiKeyRequired: false,
  baseUrlRequired: false,
  credentialPolicy: {
    apiKeyRequired: false,
    baseUrlRequired: false,
    baseUrlMode: 'optional',
    validationMode: 'model_list',
  },
  baseUrlPolicy: {
    allowOverride: false,
    requireHttps: true,
    allowPrivateNetwork: false,
    trimSuffixes: [],
  },
  modelDiscovery: {
    mode: 'shared',
    paths: [],
  },
  capabilities: {},
  runtime: {},
  uiHints: {},
  modelCount: 1,
  credentialCount: 1,
}

const account: AIAccount = {
  id: 'account-1',
  scopeKind: 'instance',
  providerId: provider.id,
  providerName: provider.displayName,
  providerKind: provider.kind,
  provider,
  label: 'Primary account',
  state: 'active',
  createdAt: '2026-08-11T00:00:00Z',
  updatedAt: '2026-08-11T00:00:00Z',
  apiKeySummary: '',
}

const model: AdminModelOption = {
  id: 'model-1',
  providerCatalogId: provider.id,
  modelName: 'Model One',
  allowedBindingPurposes: ['query_answer'],
  availabilityState: 'available',
  availableAccountIds: [account.id],
  reasoningCapability: { state: 'unconfirmed' },
  seeded: true,
  pricing: {
    cacheWriteInputPricePer1m: '0',
    cachedInputPricePer1m: '0',
    currencyCode: 'USD',
    inputPricePer1m: '0.20',
    outputPricePer1m: '1.20',
  },
}

function renderWizard(models: AdminModelOption[] = [model], providers: AIProvider[] = [provider]) {
  return render(
    <AiWizard
      onOpenChange={vi.fn()}
      selectedScope="instance"
      onScopeChange={vi.fn()}
      scopeContext={{}}
      data={{
        availableAccounts: [account],
        providers,
        models,
        isLoading: false,
        error: null,
        refetch: vi.fn(),
      }}
    />,
  )
}

async function advanceToAccountStep() {
  const user = userEvent.setup()
  await user.click(screen.getByRole('button', { name: i18n.t('admin.aiWizard.continue') }))
  await user.click(screen.getByRole('button', { name: i18n.t('admin.aiWizard.continue') }))
  return user
}

describe('AiWizard', () => {
  beforeEach(async () => {
    vi.clearAllMocks()
    await i18n.changeLanguage('en')
  })

  it('compares rates, omits unreachable models and blocks retired ones', async () => {
    renderWizard([
      model,
      { ...model, id: 'retired', modelName: 'Retired', lifecycleState: 'deprecated' },
      { ...model, id: 'unreachable', modelName: 'Unreachable', availableAccountIds: [] },
    ])
    const user = await advanceToAccountStep()

    await chooseOption(
      user,
      screen.getByRole('combobox', { name: 'Account' }),
      `${account.label} · Instance`,
    )
    await user.click(screen.getByRole('button', { name: 'Continue' }))

    expect(screen.getByRole('columnheader', { name: /Input per 1M/ })).toBeVisible()
    expect(screen.getByRole('columnheader', { name: /Output per 1M/ })).toBeVisible()
    const row = within(screen.getByRole('row', { name: /Model One/ }))
    for (const text of ['0.2', '1.2', 'USD']) expect(row.getByText(text)).toBeVisible()
    expect(screen.queryByText('Unreachable')).toBeNull()
    await user.click(screen.getByRole('button', { name: 'All' }))
    const retired = screen.getByRole('button', { name: /Retired/ })
    expect(retired).toHaveAttribute('aria-disabled', 'true')
    await user.click(retired)
    expect(retired).toHaveAttribute('aria-pressed', 'false')
    expect(screen.getByRole('button', { name: 'Create binding' })).toBeDisabled()
  })

  it('uses the created account on retry when only the binding failed', async () => {
    mocks.accountCreate.mutateAsync.mockResolvedValueOnce({ id: account.id })
    mocks.bindingCreate.mutateAsync
      .mockRejectedValueOnce(new Error('internal error'))
      .mockResolvedValueOnce({})
    renderWizard()
    const user = await advanceToAccountStep()
    await user.click(screen.getByRole('button', { name: 'Create new account' }))
    await chooseOption(
      user,
      screen.getByRole('combobox', { name: 'Provider' }),
      provider.displayName,
    )
    await user.type(screen.getByRole('textbox', { name: 'Label' }), account.label)
    await user.click(screen.getByRole('button', { name: 'Continue' }))
    await user.click(screen.getByRole('button', { name: /Model One/ }))
    await user.click(screen.getByRole('button', { name: 'Create binding' }))
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'Account created, but the binding failed.',
    )
    expect(screen.getByRole('combobox', { name: 'Account' })).toHaveTextContent(account.label)
    await user.click(screen.getByRole('button', { name: 'Continue' }))
    await user.click(screen.getByRole('button', { name: 'Create binding' }))
    expect(mocks.accountCreate.mutateAsync).toHaveBeenCalledTimes(1)
    expect(mocks.bindingCreate.mutateAsync).toHaveBeenCalledTimes(2)
    expect(mocks.bindingCreate.mutateAsync).toHaveBeenLastCalledWith({
      scopeKind: 'instance',
      bindingPurpose: 'query_answer',
      accountId: account.id,
      modelCatalogId: model.id,
    })
  })

  it('shows missing and zero pricing distinctly in the model step', async () => {
    renderWizard([
      { ...model, pricing: null },
      {
        ...model,
        id: 'zero',
        modelName: 'Free model',
        pricing: { ...model.pricing!, inputPricePer1m: '0', outputPricePer1m: '0' },
      },
    ])
    const user = await advanceToAccountStep()
    await chooseOption(
      user,
      screen.getByRole('combobox', { name: 'Account' }),
      `${account.label} · Instance`,
    )
    await user.click(screen.getByRole('button', { name: 'Continue' }))
    expect(within(screen.getByRole('row', { name: /Model One/ })).queryByText('0')).toBeNull()
    expect(within(screen.getByRole('row', { name: /Free model/ })).getAllByText('0')).toHaveLength(
      2,
    )
  })

  it('localizes the price columns and decimal separator for Russian operators', async () => {
    await i18n.changeLanguage('ru')
    renderWizard()
    const user = await advanceToAccountStep()

    await chooseOption(
      user,
      screen.getByRole('combobox', { name: i18n.t('admin.aiPanel.fields.account') }),
      `${account.label} · Инстанс`,
    )
    await user.click(screen.getByRole('button', { name: i18n.t('admin.aiWizard.continue') }))

    expect(screen.getByRole('columnheader', { name: /Ввод за 1M/ })).toBeVisible()
    expect(screen.getByRole('columnheader', { name: /Вывод за 1M/ })).toBeVisible()
    const row = within(screen.getByRole('row', { name: /Model One/ }))
    for (const text of ['0,2', '1,2', 'USD']) expect(row.getByText(text)).toBeVisible()
  })

  it('explains why the provider Base URL cannot be edited', async () => {
    renderWizard()
    const user = await advanceToAccountStep()

    await user.click(screen.getByRole('button', { name: 'Create new account' }))
    await chooseOption(
      user,
      screen.getByRole('combobox', { name: 'Provider' }),
      provider.displayName,
    )

    const baseUrlField = screen.getByRole('textbox', { name: /^Base URL/ })
    expect(baseUrlField).toBeDisabled()
    expect(baseUrlField).toHaveAccessibleDescription(
      'This endpoint is fixed by the provider catalog.',
    )
  })

  it('offers active and preview providers while excluding deprecated and disabled ones', async () => {
    renderWizard(
      [model],
      [
        provider,
        {
          ...provider,
          id: 'provider-preview',
          displayName: 'Preview One',
          lifecycleState: 'preview',
        },
        {
          ...provider,
          id: 'provider-deprecated',
          displayName: 'Old One',
          lifecycleState: 'deprecated',
        },
        {
          ...provider,
          id: 'provider-disabled',
          displayName: 'Off One',
          lifecycleState: 'disabled',
        },
      ],
    )
    const user = await advanceToAccountStep()

    await user.click(screen.getByRole('button', { name: 'Create new account' }))
    await user.click(screen.getByRole('combobox', { name: 'Provider' }))

    expect(screen.getByRole('option', { name: 'Provider One' })).toBeInTheDocument()
    expect(screen.getByRole('option', { name: 'Preview One (Preview)' })).toBeInTheDocument()
    expect(screen.queryByRole('option', { name: /Old One/ })).toBeNull()
    expect(screen.queryByRole('option', { name: /Off One/ })).toBeNull()
  })
})
