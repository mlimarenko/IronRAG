import { useEffect, useId, useMemo, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { toast } from 'sonner'

import { Field, Select } from '@/components/ui'
import type { AiBindingPurpose } from '@/shared/api/generated'
import type { AIScopeKind } from '@/shared/types'
import { Button, Modal, Segmented } from '@/shared/ui'
import {
  BINDING_PURPOSES,
  modelSupportsBindingPurpose,
  providerServesPurpose,
  purposeDescription,
  purposeLabel,
  type AiScopeContext,
} from '../model/aiConfig'
import { buildModelPickerOptions } from '../model/modelPicker'
import { ModelPickerField } from './ModelPickerField'
import { AccountFields, type AccountInput } from './AccountsSection'
import { AiScopeField, DataBoundary } from './common'
import { aiScopeLabel } from './labels'
import { useAiAdminMutations, type useAiAdminData } from './api'
import {
  errorText,
  isProviderSelectableForAccount,
  providerBaseUrlIsEditable,
  scopeBody,
} from './utils'

type AccountMode = 'existing' | 'new'

const STEPS = ['purpose', 'scope', 'account', 'model'] as const
const EMPTY_ACCOUNT: AccountInput = { providerId: '', label: '', apiKey: '', baseUrl: '' }

function isValidWizardScope(selectedScope: AIScopeKind, scopeContext: AiScopeContext): boolean {
  if (selectedScope === 'instance') return true
  if (!scopeContext.workspaceId) return false
  return selectedScope !== 'library' || Boolean(scopeContext.libraryId)
}

function isValidWizardAccount({
  mode,
  account,
  provider,
  label,
  apiKey,
  baseUrl,
}: Readonly<{
  mode: AccountMode
  account: ReturnType<typeof useAiAdminData>['availableAccounts'][number] | undefined
  provider: ReturnType<typeof useAiAdminData>['providers'][number] | undefined
  label: string
  apiKey: string
  baseUrl: string
}>): boolean {
  if (mode === 'existing') return Boolean(account)
  if (!provider || !label.trim()) return false
  if (provider.credentialPolicy.apiKeyRequired && !apiKey.trim()) return false
  if (
    providerBaseUrlIsEditable(provider) &&
    provider.credentialPolicy.baseUrlRequired &&
    !baseUrl.trim()
  ) {
    return false
  }
  return true
}

function buildWizardModelOptions({
  account,
  accountId,
  currentStep,
  models,
  mode,
  provider,
  purpose,
}: Readonly<{
  account: ReturnType<typeof useAiAdminData>['availableAccounts'][number] | undefined
  accountId: string
  currentStep: (typeof STEPS)[number]
  models: ReturnType<typeof useAiAdminData>['models']
  mode: AccountMode
  provider: ReturnType<typeof useAiAdminData>['providers'][number] | undefined
  purpose: AiBindingPurpose
}>) {
  const targetProviderId = mode === 'existing' ? account?.providerId : provider?.id
  if (currentStep !== 'model' || !targetProviderId) return []
  return buildModelPickerOptions({
    purpose,
    catalog: models.filter(
      (model) =>
        model.providerCatalogId === targetProviderId &&
        modelSupportsBindingPurpose(model, purpose) &&
        model.availabilityState !== 'unavailable' &&
        (mode === 'new' || model.availableAccountIds.includes(accountId)),
    ),
    discovered: [],
  })
}

export function AiWizard({
  data,
  onOpenChange,
  fallbackFocus,
  selectedScope,
  onScopeChange,
  scopeContext,
}: Readonly<{
  data: Pick<
    ReturnType<typeof useAiAdminData>,
    'availableAccounts' | 'providers' | 'models' | 'isLoading' | 'error' | 'refetch'
  >
  onOpenChange: (open: boolean) => void
  fallbackFocus?: () => HTMLElement | null
  selectedScope: AIScopeKind
  onScopeChange: (scope: AIScopeKind) => void
  scopeContext: AiScopeContext
}>) {
  const { t } = useTranslation()
  const mutations = useAiAdminMutations()
  const [step, setStep] = useState(0)
  const [purpose, setPurpose] = useState<AiBindingPurpose>('query_answer')
  const [draftScope, setDraftScope] = useState(selectedScope)
  const [mode, setMode] = useState<AccountMode>('existing')
  const [accountId, setAccountId] = useState('')
  const [draft, setDraft] = useState(EMPTY_ACCOUNT)
  const { providerId, label, apiKey, baseUrl } = draft
  const [modelId, setModelId] = useState('')
  const [error, setError] = useState('')
  const currentStep = STEPS[step]!
  const purposeId = useId()
  const heading = useRef<HTMLHeadingElement>(null)
  const providers = data.providers.filter(
    (entry) =>
      isProviderSelectableForAccount(entry.lifecycleState) && providerServesPurpose(entry, purpose),
  )
  const accounts = data.availableAccounts.filter(
    (entry) => entry.state === 'active' && providerServesPurpose(entry.provider, purpose),
  )
  const provider = providers.find((entry) => entry.id === providerId)
  const account = accounts.find((entry) => entry.id === accountId)
  const modelOptions = useMemo(
    () =>
      buildWizardModelOptions({
        account,
        accountId,
        currentStep,
        models: data.models,
        mode,
        provider,
        purpose,
      }),
    [account, accountId, currentStep, data.models, mode, provider, purpose],
  )
  const pending = mutations.bindingCreate.isPending || mutations.accountCreate.isPending
  const validScope = isValidWizardScope(selectedScope, scopeContext)
  const validAccount = isValidWizardAccount({ mode, account, provider, label, apiKey, baseUrl })
  const canContinue =
    !pending &&
    !data.isLoading &&
    !data.error &&
    (currentStep === 'purpose' || validScope) &&
    (step < 2 || validAccount) &&
    (currentStep !== 'model' ||
      modelOptions.some((model) => model.key === modelId && model.selectable))

  const resetAccount = () => {
    setAccountId('')
    setDraft(EMPTY_ACCOUNT)
    setModelId('')
    setError('')
  }
  // Browser history can change the scope without going through the field.
  if (draftScope !== selectedScope) {
    setDraftScope(selectedScope)
    setStep(Math.min(step, 1))
    resetAccount()
  }

  useEffect(() => {
    heading.current?.focus()
  }, [step])

  const goTo = (next: number) => {
    setError('')
    setStep(next)
  }
  const create = async () => {
    if (!canContinue) return
    setError('')
    let selectedAccountId = accountId
    try {
      if (mode === 'new' && provider) {
        const created = await mutations.accountCreate.mutateAsync({
          ...scopeBody(selectedScope, scopeContext),
          providerCatalogId: provider.id,
          label: label.trim(),
          apiKey: apiKey.trim() || undefined,
          baseUrl: providerBaseUrlIsEditable(provider) ? baseUrl.trim() || undefined : undefined,
        })
        selectedAccountId = created.id
      }
      await mutations.bindingCreate.mutateAsync({
        ...scopeBody(selectedScope, scopeContext),
        bindingPurpose: purpose,
        accountId: selectedAccountId,
        modelCatalogId: modelId,
      })
      toast.success(t('admin.aiPanel.messages.bindingSaved'))
      onOpenChange(false)
    } catch (createError) {
      if (mode === 'new' && selectedAccountId) {
        setAccountId(selectedAccountId)
        setDraft(EMPTY_ACCOUNT)
        setMode('existing')
        setStep(2)
        setError(t('admin.aiWizard.accountCreatedBindingFailed'))
      } else {
        setError(
          errorText(
            createError,
            mode === 'new'
              ? t('admin.aiPanel.messages.accountSaveFailed')
              : t('admin.aiPanel.messages.bindingSaveFailed'),
            t,
          ),
        )
      }
    }
  }

  const stepTitle = t('admin.aiWizard.step', {
    current: step + 1,
    total: STEPS.length,
    title: t(`admin.aiWizard.steps.${currentStep}.title`),
  })
  const content = [
    <div key="purpose" className="ai-wizard-choice">
      <Select<AiBindingPurpose>
        id={purposeId}
        aria-describedby={`${purposeId}-description`}
        value={purpose}
        options={BINDING_PURPOSES.map((entry) => ({ value: entry, label: purposeLabel(entry, t) }))}
        onValueChange={(next) => {
          setPurpose(next)
          resetAccount()
        }}
      />
      <p id={`${purposeId}-description`}>{purposeDescription(purpose, t)}</p>
    </div>,
    <div className="ai-wizard-choice" key="scope">
      <AiScopeField value={selectedScope} onChange={onScopeChange} />
      <p>{t('admin.aiPanel.inheritanceTooltip')}</p>
    </div>,
    <div key="account" className="ai-wizard-account">
      <Segmented
        value={mode}
        onChange={(value) => {
          if (value === mode) return
          setMode(value)
          resetAccount()
        }}
        label={t('admin.accounts')}
        items={[
          { value: 'existing', label: t('admin.aiWizard.useExistingAccount') },
          { value: 'new', label: t('admin.aiWizard.createNewAccount') },
        ]}
      />
      {mode === 'existing' ? (
        accounts.length === 0 ? (
          <p className="ai-empty">{t('admin.aiPanel.empty.noVisibleAccounts')}</p>
        ) : (
          <Field label={t('admin.aiPanel.fields.account')} required>
            {(control) => (
              <Select
                {...control}
                value={accountId}
                placeholder={t('admin.aiPanel.placeholders.selectAccount')}
                options={accounts.map((entry) => ({
                  value: entry.id,
                  label: `${entry.label} · ${aiScopeLabel(entry.scopeKind, t)}`,
                }))}
                onValueChange={(id) => {
                  setAccountId(id)
                  setModelId('')
                }}
              />
            )}
          </Field>
        )
      ) : providers.length === 0 ? (
        <p className="ai-empty">{t('admin.noProviders')}</p>
      ) : (
        <div className="field-grid">
          <AccountFields
            providers={providers}
            form={draft}
            onChange={(patch) => {
              if (patch.providerId) setModelId('')
              setDraft((current) => ({ ...current, ...patch }))
            }}
          />
        </div>
      )}
    </div>,
    <div key="model" inert={pending}>
      {modelOptions.length === 0 ? (
        <p className="ai-empty">{t('admin.aiPanel.empty.noSelectableModels')}</p>
      ) : (
        <ModelPickerField value={modelId} options={modelOptions} onChange={setModelId} />
      )}
    </div>,
  ][step]

  return (
    <Modal
      open
      onOpenChange={onOpenChange}
      fallbackFocus={fallbackFocus}
      title={t('admin.aiWizard.title')}
      initialFocus={heading}
      wide={currentStep === 'model'}
      footer={
        <>
          {step > 0 && (
            <Button type="button" disabled={pending} onClick={() => goTo(step - 1)}>
              {t('admin.aiWizard.back')}
            </Button>
          )}
          {currentStep !== 'model' ? (
            <Button
              variant="default"
              type="button"
              disabled={!canContinue}
              onClick={() => goTo(step + 1)}
            >
              {t('admin.aiWizard.continue')}
            </Button>
          ) : (
            <Button
              variant="default"
              type="button"
              disabled={!canContinue}
              aria-busy={pending}
              onClick={() => void create()}
            >
              {t('admin.aiWizard.createBinding')}
            </Button>
          )}
        </>
      }
    >
      <h3 ref={heading} className="ai-wizard-step" tabIndex={-1}>
        {currentStep === 'purpose' ? <label htmlFor={purposeId}>{stepTitle}</label> : stepTitle}
      </h3>
      {error && (
        <p role="alert" className="ai-inline-error">
          {error}
        </p>
      )}
      <DataBoundary loading={data.isLoading} error={data.error} onRetry={() => void data.refetch()}>
        {content}
      </DataBoundary>
    </Modal>
  )
}
