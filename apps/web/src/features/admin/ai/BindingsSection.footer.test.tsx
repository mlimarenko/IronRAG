import { fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import type { ComponentProps } from 'react'
import { beforeEach, describe, expect, it, vi } from 'vitest'

import i18n from '@/shared/i18n'
import { chooseOption } from '@/shared/test/chooseOption'
import { ApiError } from '@/shared/api'
import type { AIAccount, AIBinding, AIProvider } from '@/shared/types'
import type { AdminModelOption } from '../model/aiAdapter'
import type { BindingModelCard } from './bindingForm'
import { BindingsSection } from './BindingsSection'
import { ValidationHistory } from './BindingSupport'

const createMutation = () => ({ isPending: false, mutateAsync: vi.fn() })
const mutations = {
  modelCreate: createMutation(),
  modelUpdate: createMutation(),
  bindingCreate: createMutation(),
  bindingUpdate: createMutation(),
  bindingDelete: createMutation(),
  bindingValidate: { ...createMutation(), mutate: vi.fn() },
}
const fetchModelCard = vi.hoisted(() => vi.fn())
const bindingDetail = vi.hoisted(() => vi.fn())
const history = vi.hoisted(() => vi.fn().mockReturnValue({ data: [], isPending: false }))
const validation = vi.hoisted(() => vi.fn().mockReturnValue({ data: undefined, isPending: false }))
const discovered = vi.hoisted(() => ({
  models: [] as Array<{ modelName: string; inputModalities: string[]; pricing: null }>,
  failed: false,
  refetch: vi.fn(),
}))

vi.mock('./api', () => ({
  fetchBindingModelCard: fetchModelCard,
  useAiAdminMutations: () => mutations,
  useAvailableProviderModels: () => ({
    data: discovered.models,
    isFetching: false,
    isError: discovered.failed,
    refetch: discovered.refetch,
  }),
  useBindingDetail: bindingDetail,
  useBindingValidations: history,
  useBindingValidation: validation,
}))

vi.mock('@/shared/contexts/app-context', () => ({
  useApp: () => ({ locale: 'en' }),
}))

const provider: AIProvider = {
  id: 'provider-1',
  displayName: 'Provider One',
  purposeGaps: [],
  kind: 'openai-compatible',
  apiStyle: 'chat-completions',
  lifecycleState: 'active',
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
  modelDiscovery: { mode: 'shared', paths: [] },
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
  label: 'Instance account',
  state: 'active',
  createdAt: '2026-01-01T00:00:00Z',
  updatedAt: '2026-01-01T00:00:00Z',
  apiKeySummary: 'configured',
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

const instanceBinding: AIBinding = {
  id: 'binding-instance-1',
  scopeKind: 'instance',
  purpose: 'query_answer',
  accountId: account.id,
  modelCatalogId: model.id,
  state: 'active',
}

function renderSection(overrides: Partial<ComponentProps<typeof BindingsSection>> = {}) {
  bindingDetail.mockReturnValue({ data: overrides.bindingsForScope?.[0], isPending: false })
  return render(
    <BindingsSection
      selectedScope="library"
      scopeContext={{ workspaceId: 'workspace-1', libraryId: 'library-1' }}
      availableAccounts={[account]}
      models={[model]}
      bindingsForScope={[]}
      instanceBindings={[instanceBinding]}
      workspaceBindings={[]}
      {...overrides}
    />,
  )
}

describe('BindingsSection override dialog', () => {
  beforeEach(async () => {
    vi.clearAllMocks()
    discovered.models = []
    discovered.failed = false
    await i18n.changeLanguage('en')
  })

  it('offers retry without stale provider rows or an empty-catalog notice after a listing failure', async () => {
    discovered.failed = true
    discovered.models = [{ modelName: 'Stale model', inputModalities: [], pricing: null }]
    const user = userEvent.setup()
    renderSection()
    const row = screen.getByRole('listitem', { name: 'Answer Generation' })
    await user.click(within(row).getByRole('button', { name: 'Edit' }))
    const dialog = within(await screen.findByRole('dialog'))
    expect(dialog.getByRole('alert')).toHaveTextContent('Could not load models from the provider')
    expect(dialog.getByRole('row', { name: /Model One/ })).toBeVisible()
    expect(dialog.queryByText('Stale model')).toBeNull()
    expect(dialog.queryByText(/No models found/)).toBeNull()
    await user.click(dialog.getByRole('button', { name: 'Try again' }))
    expect(discovered.refetch).toHaveBeenCalledOnce()
  })

  it('creates a discovered model without inventing a zero price', async () => {
    discovered.models = [{ modelName: 'Unpriced model', inputModalities: [], pricing: null }]
    mutations.modelCreate.mutateAsync.mockResolvedValue({ id: 'created-model' })
    const user = userEvent.setup()
    renderSection()
    const row = screen.getByRole('listitem', { name: 'Answer Generation' })
    await user.click(within(row).getByRole('button', { name: 'Edit' }))
    const dialog = await screen.findByRole('dialog')
    await user.click(within(dialog).getByText('Unpriced model'))
    await user.click(within(dialog).getByRole('button', { name: 'Save' }))
    await waitFor(() =>
      expect(mutations.modelCreate.mutateAsync).toHaveBeenCalledWith(
        expect.objectContaining({ modelName: 'Unpriced model', pricing: null }),
      ),
    )
  })

  it('puts the dialog actions in the shared footer, outside the scrolling body', async () => {
    const user = userEvent.setup()
    renderSection()

    const openers = screen.getAllByRole('button', { name: 'Set up' })
    await user.click(openers[0] as HTMLElement)

    const dialog = await screen.findByRole('dialog')
    const footer = dialog.querySelector<HTMLElement>('.dialog-footer')
    const body = dialog.querySelector<HTMLElement>('.dialog-body')
    expect(footer).not.toBeNull()
    expect(body).not.toBeNull()

    const save = within(dialog).getByRole('button', { name: 'Save' })
    expect(footer).toContainElement(save)
    expect(body).not.toContainElement(save)
    expect(dialog.querySelector('form')).not.toBeNull()
  })

  it('separates the inherited route from the new selection and keeps tuning behind a disclosure', async () => {
    const user = userEvent.setup()
    renderSection()
    const row = screen.getByRole('listitem', { name: 'Answer Generation' })
    await user.click(within(row).getByRole('button', { name: 'Edit' }))
    const dialog = await screen.findByRole('dialog')
    const context = dialog.querySelector('.ai-binding-context') as HTMLElement
    expect(context).toHaveTextContent('Library')
    expect(context).toHaveTextContent('Inherited from level: Instance')
    expect(context).toHaveTextContent('Instance account')
    expect(context).toHaveTextContent('Model One')
    expect(within(dialog).getByRole('status')).toHaveTextContent('Model One')
    const parameters = dialog.querySelector('details') as HTMLDetailsElement
    expect(parameters.open).toBe(false)
    await user.click(within(dialog).getByText('Model and parameters'))
    expect(parameters.open).toBe(true)
    expect(within(dialog).getByLabelText('Temperature')).toBeVisible()
  })

  it('saves the inherited suggestion as a library override without expanding tuning', async () => {
    const user = userEvent.setup()
    renderSection()
    const row = screen.getByRole('listitem', { name: 'Answer Generation' })
    await user.click(within(row).getByRole('button', { name: 'Edit' }))
    const dialog = await screen.findByRole('dialog')
    await user.click(within(dialog).getByRole('button', { name: 'Save' }))
    await waitFor(() =>
      expect(mutations.bindingCreate.mutateAsync).toHaveBeenCalledWith({
        scopeKind: 'library',
        workspaceId: 'workspace-1',
        libraryId: 'library-1',
        bindingPurpose: 'query_answer',
        accountId: account.id,
        modelCatalogId: model.id,
        bindingState: 'active',
        systemPrompt: undefined,
        temperature: undefined,
        topP: undefined,
        maxOutputTokensOverride: undefined,
      }),
    )
    expect(mutations.bindingUpdate.mutateAsync).not.toHaveBeenCalled()
    expect(mutations.modelCreate.mutateAsync).not.toHaveBeenCalled()
  })

  it('requires an account before showing model choices and resets selection when it changes', async () => {
    const user = userEvent.setup()
    renderSection()
    const row = screen.getByRole('listitem', { name: 'Answer Generation' })
    await user.click(within(row).getByRole('button', { name: 'Edit' }))
    const dialog = await screen.findByRole('dialog')
    const selector = within(dialog).getByRole('combobox', { name: 'Account' })
    await chooseOption(user, selector, 'Select account')
    expect(within(dialog).queryByRole('table')).not.toBeInTheDocument()
    expect(selector).toHaveTextContent('Select account')
    const save = within(dialog).getByRole('button', { name: 'Save' })
    expect(save).toBeDisabled()
    await chooseOption(user, selector, `${account.label} · Instance`)
    expect(save).toBeDisabled()
    expect(within(dialog).queryByRole('status', { name: 'Model' })).toBeNull()
    expect(within(dialog).getByRole('table')).toBeVisible()
  })

  it('shows a compact inherited summary and reveals the purpose explanation on demand', async () => {
    const user = userEvent.setup()
    renderSection()
    expect(screen.getAllByRole('listitem')).toHaveLength(8)
    const row = screen.getByRole('listitem', { name: 'Answer Generation' })
    expect(row).toHaveTextContent('Inherited · Instance')
    expect(row).toHaveTextContent('Model One')
    expect(row).toHaveTextContent('Instance account')
    expect(within(row).queryByText('Active')).not.toBeInTheDocument()
    expect(within(row).queryByText('Account', { exact: true })).not.toBeInTheDocument()
    expect(within(row).getAllByRole('button')).toHaveLength(2)
    const description = within(row).getByText(
      'Generate answers grounded in retrieved library evidence.',
    )
    expect(description).not.toBeVisible()
    await user.click(within(row).getByRole('button', { name: 'Answer Generation' }))
    expect(description).toBeVisible()
  })

  it('distinguishes a missing binding from an unavailable inherited model', () => {
    renderSection({ models: [{ ...model, availableAccountIds: [] }] })
    const missing = screen.getByRole('listitem', { name: 'Document Understanding' })
    expect(missing).toHaveTextContent('Not configured')
    expect(within(missing).getByRole('button', { name: 'Set up' })).toBeVisible()
    const unavailable = screen.getByRole('listitem', { name: 'Answer Generation' })
    expect(unavailable).toHaveTextContent('Unavailable')
    expect(unavailable).toHaveTextContent('Inherited · Instance')
  })

  it('keeps local enable and inheritance reset actions inside the purpose details', async () => {
    const user = userEvent.setup()
    const local = {
      ...instanceBinding,
      id: 'local-1',
      scopeKind: 'library',
      state: 'disabled',
    } as const
    renderSection({ bindingsForScope: [local] })
    const row = screen.getByRole('listitem', { name: 'Answer Generation' })
    expect(row).toHaveTextContent('Inherited · Instance')
    expect(row).toHaveTextContent('Model One')
    expect(within(row).getByRole('checkbox', { hidden: true })).not.toBeVisible()
    await user.click(within(row).getByRole('button', { name: 'Answer Generation' }))
    await user.click(within(row).getByRole('checkbox', { name: 'Enable this binding' }))
    expect(mutations.bindingUpdate.mutateAsync).toHaveBeenCalledWith({
      id: local.id,
      body: expect.objectContaining({
        accountId: account.id,
        modelCatalogId: model.id,
        bindingState: 'active',
      }),
    })
    const reset = within(row).getByRole('button', { name: 'Use inherited settings' })
    await user.click(reset)
    expect(mutations.bindingDelete.mutateAsync).not.toHaveBeenCalled()
    const dialog = screen.getByRole('dialog', { name: 'Use inherited settings' })
    expect(dialog).toHaveAccessibleDescription(
      'Remove the custom setting for Answer Generation and use the inherited model and parameters?',
    )
    await user.click(within(dialog).getByRole('button', { name: 'Cancel' }))
    expect(mutations.bindingDelete.mutateAsync).not.toHaveBeenCalled()
    await user.click(reset)
    await user.click(
      within(screen.getByRole('dialog')).getByRole('button', { name: 'Use inherited settings' }),
    )
    expect(mutations.bindingDelete.mutateAsync).toHaveBeenCalledWith(local.id)
  })

  it('edits the disabled local record rather than the inherited record', async () => {
    const user = userEvent.setup()
    const local = {
      ...instanceBinding,
      id: 'local-1',
      scopeKind: 'library',
      state: 'disabled',
    } as const
    renderSection({ bindingsForScope: [local] })
    const row = screen.getByRole('listitem', { name: 'Answer Generation' })
    await user.click(within(row).getByRole('button', { name: 'Edit' }))
    const dialog = await screen.findByRole('dialog')
    expect(dialog).toHaveTextContent('Inherited from level: Instance')
    await user.click(within(dialog).getByRole('button', { name: 'Save' }))
    await waitFor(() =>
      expect(mutations.bindingUpdate.mutateAsync).toHaveBeenCalledWith(
        expect.objectContaining({ id: local.id }),
      ),
    )
    expect(mutations.bindingCreate.mutateAsync).not.toHaveBeenCalled()
  })

  it('keeps a disabled local record editable when no parent exists', async () => {
    const user = userEvent.setup()
    const local = {
      ...instanceBinding,
      id: 'local-1',
      scopeKind: 'library',
      state: 'disabled',
    } as const
    renderSection({ bindingsForScope: [local], instanceBindings: [] })
    const row = screen.getByRole('listitem', { name: 'Answer Generation' })
    expect(row).toHaveTextContent('Not configured')
    await user.click(within(row).getByRole('button', { name: 'Edit' }))
    expect(await screen.findByRole('dialog')).toBeVisible()
  })

  it('only edits a fresh matching binding and retries a failed read without saving list values', async () => {
    const user = userEvent.setup()
    const local = { ...libraryBinding({}), systemPrompt: 'From list' }
    const refetch = vi.fn()
    renderSection({ bindingsForScope: [local] })
    const result = { data: local, isFetching: true, isError: false, refetch }
    bindingDetail.mockReturnValue(result)
    const row = screen.getByRole('listitem', { name: 'Answer Generation' })
    const edit = within(row).getByRole('button', { name: 'Edit' })
    await user.click(edit)
    const save = () => within(screen.getByRole('dialog')).getByRole('button', { name: 'Save' })
    expect(save()).toBeDisabled()
    expect(screen.queryByDisplayValue('From list')).toBeNull()
    await user.keyboard('{Escape}')
    result.isFetching = false
    result.isError = true
    await user.click(edit)
    expect(screen.getByRole('alert')).toHaveTextContent(
      'Could not load the current binding settings',
    )
    await user.click(screen.getByRole('button', { name: 'Try again' }))
    expect(refetch).toHaveBeenCalledOnce()
    expect(save()).toBeDisabled()
    await user.keyboard('{Escape}')
    result.isError = false
    result.data = { ...local, id: 'other' }
    await user.click(edit)
    expect(save()).toBeDisabled()
    expect(screen.queryByRole('button', { name: 'Validate binding' })).toBeNull()
    await user.keyboard('{Escape}')
    result.data = { ...local, systemPrompt: 'From detail' }
    const dialog = await openAnswerDialog(user)
    expect(within(dialog).getByDisplayValue('From detail')).toBeVisible()
    await user.click(save())
    expect(mutations.bindingUpdate.mutateAsync).toHaveBeenCalledOnce()
    expect(mutations.bindingUpdate.mutateAsync).toHaveBeenCalledWith({
      id: local.id,
      body: expect.objectContaining({ systemPrompt: 'From detail' }),
    })
  })

  it('does not offer inheritance reset for an instance binding', async () => {
    const user = userEvent.setup()
    renderSection({ selectedScope: 'instance', bindingsForScope: [instanceBinding] })
    const row = screen.getByRole('listitem', { name: 'Answer Generation' })
    await user.click(within(row).getByRole('button', { name: 'Answer Generation' }))
    expect(within(row).getByRole('checkbox', { name: 'Enable this binding' })).toBeChecked()
    expect(
      within(row).queryByRole('button', { name: 'Use inherited settings' }),
    ).not.toBeInTheDocument()
  })

  it('resumes a pending check once, retries a read failure and replaces the same result in place', async () => {
    const user = userEvent.setup()
    const attempt = {
      id: 'check',
      bindingId: 'local',
      validationState: 'pending',
      checkedAt: '2026-01-05T00:00:00Z',
    }
    const list = { data: [attempt], refetch: vi.fn() }
    const current = { data: attempt, isError: false, refetch: vi.fn() }
    history.mockReturnValue(list)
    validation.mockReturnValue(current)
    const section = () => <ValidationHistory bindingId="local" />
    const { rerender } = render(section())
    const validate = screen.getByRole('button', { name: 'Validate binding' })
    expect(validate).toBeDisabled()
    expect(screen.getAllByText('Waiting for the provider')).toHaveLength(1)
    expect(validation).toHaveBeenCalledWith('local', 'check')
    current.isError = true
    rerender(section())
    expect(screen.queryByText('Waiting for the provider')).toBeNull()
    await user.click(screen.getByRole('button', { name: 'Try again' }))
    expect(current.refetch).toHaveBeenCalledOnce()
    expect(mutations.bindingValidate.mutate).not.toHaveBeenCalled()
    current.isError = false
    current.data = { ...attempt, validationState: 'succeeded' }
    rerender(section())
    expect(screen.queryByText('Waiting for the provider')).toBeNull()
    expect(screen.getByText('Succeeded')).toBeVisible()
    expect(list.refetch).toHaveBeenCalledOnce()
    await user.click(validate)
    expect(mutations.bindingValidate.mutate).toHaveBeenCalledWith('local')
    history.mockReturnValue({ data: [], isPending: false })
    validation.mockReturnValue({ data: undefined, isPending: false })
  })
})

const EVIDENCE = 'https://developers.openai.com/api/docs/guides/reasoning'

const chatProvider: AIProvider = {
  ...provider,
  capabilities: { chat: 'supported' },
  runtime: { kind: 'openai_compatible' },
}

const chatAccount: AIAccount = { ...account, provider: chatProvider }

const confirmedModel: AdminModelOption = {
  ...model,
  reasoningCapability: {
    state: 'confirmed',
    mode: 'none',
    wire: 'reasoning_effort_none',
    evidence: EVIDENCE,
  },
}

const secondModel: AdminModelOption = {
  ...model,
  id: 'model-2',
  modelName: 'Model Two',
  reasoningCapability: { state: 'unconfirmed' },
}

function libraryBinding(extraParams: Record<string, unknown>): AIBinding {
  return { ...instanceBinding, id: 'local-1', scopeKind: 'library', extraParams }
}

async function openAnswerDialog(user: ReturnType<typeof userEvent.setup>) {
  const row = screen.getByRole('listitem', { name: 'Answer Generation' })
  await user.click(within(row).getByRole('button', { name: 'Edit' }))
  const dialog = await screen.findByRole('dialog')
  // The reasoning, raw-JSON and tuning controls live behind the "Model and
  // parameters" disclosure; open it so the controls are visible.
  if (!(dialog.querySelector('details') as HTMLDetailsElement).open) {
    await user.click(within(dialog).getByText('Model and parameters'))
  }
  return dialog
}

describe('BindingsSection reasoning selector', () => {
  beforeEach(async () => {
    vi.clearAllMocks()
    await i18n.changeLanguage('en')
  })

  it('round-trips a saved mode and keeps the managed key out of the raw JSON', async () => {
    const user = userEvent.setup()
    renderSection({
      models: [confirmedModel],
      availableAccounts: [chatAccount],
      bindingsForScope: [libraryBinding({ seed: 7, reasoningMode: { version: 1, mode: 'none' } })],
    })
    const dialog = await openAnswerDialog(user)

    expect(within(dialog).getByLabelText('Reasoning mode')).toHaveTextContent('Off')
    const raw = within(dialog).getByLabelText<HTMLTextAreaElement>(/Additional parameters/)
    expect(raw.value).toContain('"seed": 7')
    expect(raw.value).not.toContain('reasoningMode')

    await user.click(within(dialog).getByRole('button', { name: 'Save' }))
    await waitFor(() =>
      expect(mutations.bindingUpdate.mutateAsync).toHaveBeenCalledWith({
        id: 'local-1',
        body: expect.objectContaining({
          extraParametersJson: { seed: 7, reasoningMode: { version: 1, mode: 'none' } },
        }),
      }),
    )
  })

  it('saves an explicit Off selection as the typed envelope', async () => {
    const user = userEvent.setup()
    renderSection({ models: [confirmedModel], availableAccounts: [chatAccount] })
    const dialog = await openAnswerDialog(user)

    await chooseOption(user, within(dialog).getByLabelText('Reasoning mode'), 'Off')
    await user.click(within(dialog).getByRole('button', { name: 'Save' }))
    await waitFor(() =>
      expect(mutations.bindingCreate.mutateAsync).toHaveBeenCalledWith(
        expect.objectContaining({
          bindingPurpose: 'query_answer',
          extraParametersJson: { reasoningMode: { version: 1, mode: 'none' } },
        }),
      ),
    )
  })

  it('reopens the mode returned by a save rather than the original binding snapshot', async () => {
    const user = userEvent.setup()
    let persisted = libraryBinding({ vendor_extension: { keep: 7 } })
    const props: ComponentProps<typeof BindingsSection> = {
      selectedScope: 'library',
      scopeContext: { workspaceId: 'workspace-1', libraryId: 'library-1' },
      availableAccounts: [chatAccount],
      models: [confirmedModel],
      bindingsForScope: [persisted],
      instanceBindings: [instanceBinding],
      workspaceBindings: [],
    }
    mutations.bindingUpdate.mutateAsync.mockImplementationOnce(async ({ body }) => {
      persisted = {
        ...persisted,
        accountId: body.accountId,
        modelCatalogId: body.modelCatalogId,
        extraParams: body.extraParametersJson,
      }
      return persisted
    })
    bindingDetail.mockImplementation(() => ({ data: persisted, isPending: false }))
    const view = render(<BindingsSection {...props} />)
    const dialog = await openAnswerDialog(user)
    await chooseOption(user, within(dialog).getByLabelText('Reasoning mode'), 'Off')
    await user.click(within(dialog).getByRole('button', { name: 'Save' }))
    await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument())
    view.rerender(<BindingsSection {...props} bindingsForScope={[persisted]} />)
    const reopened = await openAnswerDialog(user)
    expect(within(reopened).getByLabelText('Reasoning mode')).toHaveTextContent('Off')
    expect(
      within(reopened).getByLabelText<HTMLTextAreaElement>(/Additional parameters/).value,
    ).toContain('"keep": 7')
    expect(within(reopened).getByRole('button', { name: 'Save' })).toBeEnabled()
    expect(persisted.extraParams).toEqual({
      vendor_extension: { keep: 7 },
      reasoningMode: { version: 1, mode: 'none' },
    })
  })

  it('explains an unconfirmed pair read-only instead of offering a mode', async () => {
    const user = userEvent.setup()
    renderSection()
    const dialog = await openAnswerDialog(user)

    expect(within(dialog).getByText(/No reasoning mode is confirmed/)).toBeVisible()
    expect(within(dialog).queryByLabelText('Reasoning mode')).not.toBeInTheDocument()
  })

  it('preserves historical raw reasoning while editing an unconfirmed binding', async () => {
    const user = userEvent.setup()
    renderSection({
      availableAccounts: [chatAccount],
      bindingsForScope: [
        libraryBinding({ reasoning_effort: 'high', thinking: { type: 'enabled' } }),
      ],
    })
    const dialog = await openAnswerDialog(user)
    expect(within(dialog).queryByText('Reasoning')).not.toBeInTheDocument()
    expect(within(dialog).queryByRole('combobox', { name: /^Reasoning\b/ })).not.toBeInTheDocument()
    expect(within(dialog).queryByLabelText('Reasoning mode')).not.toBeInTheDocument()
    await user.clear(within(dialog).getByLabelText('Temperature'))
    await user.type(within(dialog).getByLabelText('Temperature'), '0.5')
    await user.click(within(dialog).getByRole('button', { name: 'Save' }))
    await waitFor(() =>
      expect(mutations.bindingUpdate.mutateAsync).toHaveBeenCalledWith({
        id: 'local-1',
        body: expect.objectContaining({
          temperature: 0.5,
          extraParametersJson: { reasoning_effort: 'high', thinking: { type: 'enabled' } },
        }),
      }),
    )
  })

  it('revalidates a pending selection when the model changes and blocks until Unset', async () => {
    const user = userEvent.setup()
    renderSection({ models: [confirmedModel, secondModel], availableAccounts: [chatAccount] })
    const dialog = await openAnswerDialog(user)

    await chooseOption(user, within(dialog).getByLabelText('Reasoning mode'), 'Off')
    await user.click(within(dialog).getByRole('button', { name: /Model Two/ }))

    expect(await within(dialog).findByText(/The selected mode is not confirmed/)).toBeVisible()
    const save = within(dialog).getByRole('button', { name: 'Save' })
    expect(save).toBeDisabled()

    const unset = within(dialog).getByRole('button', { name: 'Unset' })
    unset.focus()
    await user.keyboard('{Enter}')
    expect(save).toBeEnabled()
  })

  it.each(['reasoning_effort_none', 'thinking_disabled'] as const)(
    'requires a new decision when another confirmed model uses %s',
    async (wire) => {
      const user = userEvent.setup()
      const other = {
        ...secondModel,
        reasoningCapability: { ...confirmedModel.reasoningCapability, wire },
      } as AdminModelOption
      renderSection({ models: [confirmedModel, other], availableAccounts: [chatAccount] })
      const dialog = await openAnswerDialog(user)
      await chooseOption(user, within(dialog).getByLabelText('Reasoning mode'), 'Off')
      await user.click(within(dialog).getByRole('button', { name: /Model Two/ }))
      const save = within(dialog).getByRole('button', { name: 'Save' })
      expect(save).toBeDisabled()
      expect(mutations.bindingCreate.mutateAsync).not.toHaveBeenCalled()
      await user.click(within(dialog).getByRole('button', { name: /Model One/ }))
      expect(save).toBeDisabled()
      await user.click(within(dialog).getByRole('button', { name: /Model Two/ }))
      await user.click(within(dialog).getByRole('button', { name: 'Confirm for this pair' }))
      expect(save).toBeEnabled()
      await user.click(save)
      await waitFor(() =>
        expect(mutations.bindingCreate.mutateAsync).toHaveBeenCalledWith(
          expect.objectContaining({
            modelCatalogId: other.id,
            extraParametersJson: { reasoningMode: { version: 1, mode: 'none' } },
          }),
        ),
      )
    },
  )

  it.each(['account', 'provider'] as const)(
    'invalidates the reasoning decision across a confirmed %s change',
    async (change) => {
      const user = userEvent.setup()
      const otherProvider =
        change === 'provider' ? { ...chatProvider, id: 'provider-2' } : chatProvider
      const otherAccount = {
        ...chatAccount,
        id: 'account-2',
        providerId: otherProvider.id,
        provider: otherProvider,
        label: 'Other account',
      }
      const firstModel = {
        ...confirmedModel,
        availableAccountIds: [chatAccount.id, otherAccount.id],
      }
      const otherModel =
        change === 'provider'
          ? {
              ...firstModel,
              id: 'model-2',
              modelName: 'Model Two',
              providerCatalogId: otherProvider.id,
            }
          : firstModel
      renderSection({
        availableAccounts: [chatAccount, otherAccount],
        models: change === 'provider' ? [firstModel, otherModel] : [firstModel],
      })
      const dialog = await openAnswerDialog(user)
      await chooseOption(user, within(dialog).getByLabelText('Reasoning mode'), 'Off')
      await chooseOption(
        user,
        within(dialog).getByRole('combobox', { name: 'Account' }),
        `${otherAccount.label} · Instance`,
      )
      await user.click(
        within(dialog).getByRole('button', { name: new RegExp(otherModel.modelName) }),
      )
      expect(within(dialog).getByRole('button', { name: 'Save' })).toBeDisabled()
      await user.click(within(dialog).getByRole('button', { name: 'Unset' }))
      await user.click(within(dialog).getByRole('button', { name: 'Save' }))
      await waitFor(() =>
        expect(mutations.bindingCreate.mutateAsync).toHaveBeenCalledWith(
          expect.objectContaining({ accountId: otherAccount.id, modelCatalogId: otherModel.id }),
        ),
      )
      expect(mutations.bindingCreate.mutateAsync.mock.calls[0]?.[0]).not.toHaveProperty(
        'extraParametersJson',
      )
    },
  )

  it.each([
    {
      model: confirmedModel,
      selection: { version: 2, mode: 'none' },
      error: /not a readable form/,
    },
    {
      model: secondModel,
      selection: { version: 1, mode: 'none' },
      error: /The selected mode is not confirmed/,
    },
  ])(
    'reveals a stored blocking error without manually opening parameters: $selection.version',
    async (fixture) => {
      const user = userEvent.setup()
      renderSection({
        models: [fixture.model],
        availableAccounts: [chatAccount],
        bindingsForScope: [
          {
            ...libraryBinding({ reasoningMode: fixture.selection }),
            modelCatalogId: fixture.model.id,
          },
        ],
      })
      await user.click(
        within(screen.getByRole('listitem', { name: 'Answer Generation' })).getByRole('button', {
          name: 'Edit',
        }),
      )
      const dialog = await screen.findByRole('dialog')
      expect((dialog.querySelector('details') as HTMLDetailsElement).open).toBe(true)
      expect(within(dialog).getByText(fixture.error)).toBeVisible()
      expect(within(dialog).getByRole('button', { name: 'Unset' })).toBeVisible()
    },
  )

  it('shows a saved unreadable selection honestly and only Unset resolves it', async () => {
    const user = userEvent.setup()
    renderSection({
      models: [confirmedModel],
      availableAccounts: [chatAccount],
      bindingsForScope: [libraryBinding({ reasoningMode: { version: 2, mode: 'none' } })],
    })
    const dialog = await openAnswerDialog(user)

    expect(within(dialog).getByText(/not a readable form/)).toBeVisible()
    expect(within(dialog).getByLabelText('Reasoning mode')).toHaveTextContent(
      'Default (provider policy)',
    )
    expect(within(dialog).getByLabelText('Reasoning mode')).toBeDisabled()
    const save = within(dialog).getByRole('button', { name: 'Save' })
    expect(save).toBeDisabled()

    await user.click(within(dialog).getByRole('button', { name: 'Unset' }))
    expect(save).toBeEnabled()
  })

  it('explains a raw conflict and removes only the conflicting parameter on demand', async () => {
    const user = userEvent.setup()
    renderSection({
      models: [confirmedModel],
      availableAccounts: [chatAccount],
      bindingsForScope: [
        libraryBinding({
          seed: 1,
          reasoningMode: { version: 1, mode: 'none' },
          reasoning_effort: 'high',
        }),
      ],
    })
    const dialog = await openAnswerDialog(user)

    expect(
      within(dialog).getByText(/disagrees with the confirmed reasoning_effort = none/),
    ).toBeVisible()
    const save = within(dialog).getByRole('button', { name: 'Save' })
    expect(save).toBeDisabled()

    await user.click(within(dialog).getByRole('button', { name: 'Remove `reasoning_effort`' }))
    expect(save).toBeEnabled()
    await user.click(save)
    await waitFor(() =>
      expect(mutations.bindingUpdate.mutateAsync).toHaveBeenCalledWith({
        id: 'local-1',
        body: expect.objectContaining({
          extraParametersJson: { seed: 1, reasoningMode: { version: 1, mode: 'none' } },
        }),
      }),
    )
  })

  it('rejects a reasoningMode typed into the raw JSON instead of silently honoring it', async () => {
    const user = userEvent.setup()
    renderSection({
      models: [confirmedModel],
      availableAccounts: [chatAccount],
      bindingsForScope: [libraryBinding({ seed: 1 })],
    })
    const dialog = await openAnswerDialog(user)

    const raw = within(dialog).getByLabelText(/Additional parameters/)
    fireEvent.change(raw, {
      target: { value: '{"reasoningMode": {"version": 1, "mode": "none"}}' },
    })

    expect(within(dialog).getByText(/must not set `reasoningMode`/)).toBeVisible()
    const save = within(dialog).getByRole('button', { name: 'Save' })
    expect(save).toBeDisabled()

    await user.click(within(dialog).getByRole('button', { name: 'Remove it from the JSON' }))
    expect(save).toBeEnabled()
  })

  it('preserves an invalid saved selection when removing a separate raw-editor key', async () => {
    const user = userEvent.setup()
    renderSection({
      models: [confirmedModel],
      availableAccounts: [chatAccount],
      bindingsForScope: [libraryBinding({ seed: 1, reasoningMode: { version: 2, mode: 'none' } })],
    })
    const dialog = await openAnswerDialog(user)
    fireEvent.change(within(dialog).getByLabelText(/Additional parameters/), {
      target: { value: '{"seed":1,"reasoningMode":{"version":1,"mode":"none"}}' },
    })
    await user.click(within(dialog).getByRole('button', { name: 'Remove it from the JSON' }))
    expect(within(dialog).getByText(/not a readable form/)).toBeVisible()
    expect(within(dialog).getByRole('button', { name: 'Save' })).toBeDisabled()
    await user.click(within(dialog).getByRole('button', { name: 'Unset' }))
    await user.click(within(dialog).getByRole('button', { name: 'Save' }))
    await waitFor(() =>
      expect(mutations.bindingUpdate.mutateAsync).toHaveBeenCalledWith({
        id: 'local-1',
        body: expect.objectContaining({ extraParametersJson: { seed: 1 } }),
      }),
    )
  })

  it('labels and describes the reasoning selector for assistive technology', async () => {
    const user = userEvent.setup()
    renderSection({ models: [confirmedModel], availableAccounts: [chatAccount] })
    const dialog = await openAnswerDialog(user)

    const select = within(dialog).getByLabelText('Reasoning mode')
    expect(select).toHaveAccessibleName('Reasoning mode')
    expect(select).toHaveAccessibleDescription(/Default lets the provider decide/)
    select.focus()
    expect(select).toHaveFocus()
    await chooseOption(user, select, 'Off')
    expect(select).toHaveTextContent('Off')
    await chooseOption(user, select, 'Default (provider policy)')
    expect(select).toHaveTextContent('Default (provider policy)')
  })

  it('does not surface the raw backend reasoning error to the operator', async () => {
    const user = userEvent.setup()
    renderSection({
      models: [confirmedModel],
      availableAccounts: [chatAccount],
      bindingsForScope: [libraryBinding({ reasoningMode: { version: 1, mode: 'none' } })],
    })
    mutations.bindingUpdate.mutateAsync.mockRejectedValueOnce(
      new ApiError(400, {
        detail:
          'extraParametersJson.reasoningMode mode `none` is not confirmed for provider `openai` model `x`',
      }),
    )
    const dialog = await openAnswerDialog(user)

    await user.click(within(dialog).getByRole('button', { name: 'Save' }))
    expect(
      await within(dialog).findByText(/The server rejected this reasoning selection/),
    ).toBeVisible()
    expect(within(dialog).queryByText(/not confirmed for provider/)).not.toBeInTheDocument()
  })
})

describe('BindingsSection model purpose extension', () => {
  const purposeModel: AdminModelOption = {
    ...model,
    allowedBindingPurposes: ['agent'],
    seeded: false,
  }
  const freshCard: BindingModelCard = {
    lifecycleState: 'preview',
    purposes: ['agent', 'embed_chunk'],
    contextWindow: 131072,
    maxOutputTokens: 8192,
    pricing: {
      currencyCode: 'EUR',
      inputPricePer1m: '1.50',
      cachedInputPricePer1m: '0.30',
      cacheWriteInputPricePer1m: null,
      outputPricePer1m: '9.00',
      longContext: {
        thresholdTokens: 200000,
        inputPricePer1m: '3.00',
        cachedInputPricePer1m: '0.60',
        outputPricePer1m: '18.00',
      },
    },
  }
  const localBinding = { ...libraryBinding({}), purpose: 'query_answer' as const }

  function renderExtensionDialog() {
    return renderSection({ models: [purposeModel], bindingsForScope: [localBinding] })
  }

  beforeEach(async () => {
    vi.clearAllMocks()
    fetchModelCard.mockReset()
    for (const mutation of Object.values(mutations)) {
      mutation.mutateAsync.mockReset()
      mutation.mutateAsync.mockResolvedValue(undefined)
    }
    await i18n.changeLanguage('en')
  })

  it('extends the purpose from a fresh card, repeating its limits and tariff', async () => {
    const user = userEvent.setup()
    fetchModelCard.mockResolvedValue(freshCard)
    renderExtensionDialog()
    const dialog = await openAnswerDialog(user)

    await user.click(within(dialog).getByRole('button', { name: 'Save' }))

    await waitFor(() =>
      expect(mutations.modelUpdate.mutateAsync).toHaveBeenCalledWith({
        id: model.id,
        body: {
          lifecycleState: 'preview',
          allowedBindingPurposes: ['agent', 'embed_chunk', 'query_answer'],
          contextWindow: 131072,
          maxOutputTokens: 8192,
          pricing: freshCard.pricing,
        },
      }),
    )
    expect(fetchModelCard).toHaveBeenCalledWith({
      modelId: model.id,
      providerCatalogId: provider.id,
      modelName: model.modelName,
    })
    expect(mutations.modelUpdate.mutateAsync.mock.calls[0]?.[0].body).not.toHaveProperty(
      'metadataJson',
    )
    await waitFor(() =>
      expect(mutations.bindingUpdate.mutateAsync).toHaveBeenCalledWith({
        id: 'local-1',
        body: expect.objectContaining({ accountId: account.id, modelCatalogId: model.id }),
      }),
    )
  })

  it('skips the model PATCH when the fresh card already carries the purpose', async () => {
    const user = userEvent.setup()
    fetchModelCard.mockResolvedValue({
      ...freshCard,
      purposes: [...freshCard.purposes, 'query_answer'],
    })
    renderExtensionDialog()
    const dialog = await openAnswerDialog(user)

    await user.click(within(dialog).getByRole('button', { name: 'Save' }))

    await waitFor(() =>
      expect(mutations.bindingUpdate.mutateAsync).toHaveBeenCalledWith({
        id: 'local-1',
        body: expect.objectContaining({ modelCatalogId: model.id }),
      }),
    )
    expect(mutations.modelUpdate.mutateAsync).not.toHaveBeenCalled()
  })

  it('changes nothing when the fresh card is incomplete', async () => {
    const user = userEvent.setup()
    fetchModelCard.mockResolvedValue(null)
    renderExtensionDialog()
    const dialog = await openAnswerDialog(user)

    await user.click(within(dialog).getByRole('button', { name: 'Save' }))

    expect(
      await within(dialog).findByText('Could not load the current model settings.'),
    ).toBeVisible()
    expect(mutations.modelUpdate.mutateAsync).not.toHaveBeenCalled()
    expect(mutations.bindingUpdate.mutateAsync).not.toHaveBeenCalled()
    expect(screen.getByRole('dialog')).toBeVisible()
  })

  it('changes nothing when the fresh card cannot be read', async () => {
    const user = userEvent.setup()
    fetchModelCard.mockRejectedValue(new Error('network down'))
    renderExtensionDialog()
    const dialog = await openAnswerDialog(user)

    await user.click(within(dialog).getByRole('button', { name: 'Save' }))

    expect(
      await within(dialog).findByText('Could not load the current model settings.'),
    ).toBeVisible()
    expect(mutations.modelUpdate.mutateAsync).not.toHaveBeenCalled()
    expect(mutations.bindingUpdate.mutateAsync).not.toHaveBeenCalled()
  })

  it('recovers when a later save reads a complete card', async () => {
    const user = userEvent.setup()
    fetchModelCard.mockResolvedValueOnce(null).mockResolvedValueOnce(freshCard)
    renderExtensionDialog()
    const dialog = await openAnswerDialog(user)

    await user.click(within(dialog).getByRole('button', { name: 'Save' }))
    expect(
      await within(dialog).findByText('Could not load the current model settings.'),
    ).toBeVisible()

    await user.click(within(dialog).getByRole('button', { name: 'Save' }))

    await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument())
    expect(mutations.modelUpdate.mutateAsync).toHaveBeenCalledTimes(1)
    expect(mutations.bindingUpdate.mutateAsync).toHaveBeenCalledTimes(1)
  })

  it('keeps the dialog open when the model PATCH fails and does not save the binding', async () => {
    const user = userEvent.setup()
    fetchModelCard.mockResolvedValue(freshCard)
    mutations.modelUpdate.mutateAsync.mockRejectedValue(new Error('model update failed'))
    renderExtensionDialog()
    const dialog = await openAnswerDialog(user)

    await user.click(within(dialog).getByRole('button', { name: 'Save' }))

    expect(await within(dialog).findByRole('alert')).toHaveTextContent('Failed to save model.')
    expect(mutations.bindingUpdate.mutateAsync).not.toHaveBeenCalled()
    expect(screen.getByRole('dialog')).toBeVisible()
  })

  it('retries the binding save without repeating a PATCH that already landed', async () => {
    const user = userEvent.setup()
    fetchModelCard
      .mockResolvedValueOnce(freshCard)
      .mockResolvedValueOnce({ ...freshCard, purposes: [...freshCard.purposes, 'query_answer'] })
    mutations.bindingUpdate.mutateAsync
      .mockRejectedValueOnce(new Error('binding save failed'))
      .mockResolvedValueOnce(undefined)
    renderExtensionDialog()
    const dialog = await openAnswerDialog(user)

    await user.click(within(dialog).getByRole('button', { name: 'Save' }))
    expect(await within(dialog).findByRole('alert')).toHaveTextContent('Failed to save binding.')
    expect(mutations.modelUpdate.mutateAsync).toHaveBeenCalledTimes(1)

    await user.click(within(dialog).getByRole('button', { name: 'Save' }))

    await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument())
    expect(mutations.modelUpdate.mutateAsync).toHaveBeenCalledTimes(1)
    expect(mutations.bindingUpdate.mutateAsync).toHaveBeenCalledTimes(2)
    expect(fetchModelCard).toHaveBeenCalledTimes(2)
  })
})
