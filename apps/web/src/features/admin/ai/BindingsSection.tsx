import { useId, useMemo, useState, type FormEvent } from 'react'
import { useTranslation } from 'react-i18next'
import { toast } from 'sonner'

import { Checkbox, Field, Select, Textarea, TextField } from '@/components/ui'
import type { AiBindingPurpose } from '@/shared/api/generated'
import { getApiProblem } from '@/shared/api'
import { bindingStateLabel } from '@/shared/lib/enumLabels'
import type { AIAccount, AIBinding, AIBindingState, AIScopeKind } from '@/shared/types'
import {
  Badge,
  Button,
  ConfirmAction,
  ErrorState,
  LoadingState,
  Modal,
  Panel,
  SettingsList,
  SettingsListItem,
} from '@/shared/ui'
import type { AdminModelOption } from '../model/aiAdapter'
import { buildModelPickerOptions, type ModelPickerOption } from '../model/modelPicker'
import { OPENAI_COMPATIBLE_RUNTIME_KIND } from '../model/reasoningCapability'
import { ModelPickerField } from './ModelPickerField'
import { ReasoningField } from './ReasoningField'
import { DataBoundary } from './common'
import {
  BINDING_PURPOSES,
  isDecisionBindingPurpose,
  providerServesPurpose,
  purposeDescription,
  purposeLabel,
  resolveBindingForPurpose,
  suggestBindingSelection,
  type AiScopeContext,
  type BindingResolution,
} from '../model/aiConfig'
import {
  fetchBindingModelCard,
  useAiAdminMutations,
  useAvailableProviderModels,
  useBindingDetail,
} from './api'
import { BindingRoute, ValidationHistory } from './BindingSupport'
import {
  EMPTY_BINDING_FORM,
  SERVICE_TIERS,
  applyManagedReasoningMode,
  deriveReasoningJournal,
  formFromBinding,
  requestTuningValue,
  withRequestTuning,
  withoutExtraParameter,
  withoutManagedReasoningMode,
  type BindingForm,
  type ManagedReasoningMode,
} from './bindingForm'
import { aiScopeLabel } from './labels'
import { editorRecord, errorText, parseJsonObject, scopeBody } from './utils'

export function BindingsSection({
  selectedScope,
  scopeContext,
  availableAccounts,
  models,
  bindingsForScope,
  instanceBindings,
  workspaceBindings,
}: Readonly<{
  selectedScope: AIScopeKind
  scopeContext: AiScopeContext
  availableAccounts: AIAccount[]
  models: AdminModelOption[]
  bindingsForScope: AIBinding[]
  instanceBindings: AIBinding[]
  workspaceBindings: AIBinding[]
}>) {
  const { t } = useTranslation()
  const mutations = useAiAdminMutations()
  const formId = useId()
  const [editingPurpose, setEditingPurpose] = useState<AiBindingPurpose | null>(null)
  const [editingBindingId, setEditingBindingId] = useState<string | null>(null)
  const [draft, setForm] = useState<BindingForm | null>(null)
  const [error, setError] = useState('')
  const [saving, setSaving] = useState(false)
  const detail = useBindingDetail(editingBindingId)
  const resolutionByPurpose = useMemo(
    () =>
      new Map(
        BINDING_PURPOSES.map((purpose) => [
          purpose,
          resolveBindingForPurpose({
            purpose,
            selectedScope,
            bindingsForScope,
            instanceBindings,
            workspaceBindings,
          }),
        ]),
      ),
    [bindingsForScope, instanceBindings, selectedScope, workspaceBindings],
  )
  const resolution = editingPurpose ? resolutionByPurpose.get(editingPurpose) : undefined
  const { record, loading, unavailable: readFailed } = editorRecord(editingBindingId, detail)
  const unavailable =
    readFailed ||
    (resolution?.localBinding?.id ?? null) !== editingBindingId ||
    (record &&
      (record.purpose !== editingPurpose ||
        record.scopeKind !== selectedScope ||
        record.workspaceId !== resolution?.localBinding?.workspaceId ||
        record.libraryId !== resolution?.localBinding?.libraryId))
  const form = draft ?? (record ? formFromBinding(record) : EMPTY_BINDING_FORM)
  const selectedAccount = availableAccounts.find((account) => account.id === form.accountId)
  const serviceTier = requestTuningValue(form.extraJson, 'serviceTier')
  const availableModels = useAvailableProviderModels(
    editingPurpose && !loading && !unavailable && selectedAccount ? selectedAccount.id : null,
  )
  const discovered = availableModels.isError ? undefined : availableModels.data
  const options = useMemo(() => {
    if (!selectedAccount || !editingPurpose) return []
    return buildModelPickerOptions({
      purpose: editingPurpose,
      catalog: models.filter((model) => model.providerCatalogId === selectedAccount.providerId),
      discovered: discovered ?? [],
    })
  }, [editingPurpose, models, selectedAccount, discovered])
  const selectableOptions = options.filter((option) => option.selectable)
  const selectedOption = options.find((option) => option.key === form.modelId)
  const selectedModel = models.find((model) => model.id === selectedOption?.modelCatalogId)
  const selectedUnavailable = Boolean(
    selectedAccount &&
    selectedModel &&
    !selectedModel.availableAccountIds.includes(selectedAccount.id),
  )
  const reasoning = deriveReasoningJournal({
    purpose: editingPurpose,
    hasSelectedAccount: Boolean(selectedAccount),
    capability: selectedModel?.reasoningCapability,
    runtimeCapable: selectedAccount?.provider?.runtime?.kind === OPENAI_COMPATIBLE_RUNTIME_KIND,
    form,
  })
  const canSave =
    !loading &&
    !unavailable &&
    !saving &&
    !mutations.bindingUpdate.isPending &&
    selectedAccount?.state === 'active' &&
    selectedOption?.selectable &&
    !selectedUnavailable &&
    !reasoning.blocked

  const close = () => {
    setEditingPurpose(null)
    setEditingBindingId(null)
    setForm(null)
    setError('')
  }
  const open = (purpose: AiBindingPurpose) => {
    const resolved = resolutionByPurpose.get(purpose)
    setEditingPurpose(purpose)
    setEditingBindingId(resolved?.localBinding?.id ?? null)
    if (!resolved?.localBinding) {
      const suggestion = suggestBindingSelection({
        purpose,
        availableAccounts,
        models,
        preferredAccountId: resolved?.effectiveBinding?.accountId,
        preferredModelCatalogId: resolved?.effectiveBinding?.modelCatalogId,
      })
      setForm({
        ...EMPTY_BINDING_FORM,
        accountId: suggestion.accountId,
        modelId: suggestion.modelCatalogId,
      })
    }
  }
  /**
   * The catalog id for whatever the operator picked, creating or extending the
   * row when the pick came from the provider's live listing rather than the
   * catalog. A binding can only point at a catalog row, so this is the step
   * that turns "the provider offers this" into something bindable.
   *
   * Fields come from what the provider published: absent means absent.
   */
  const catalogIdForSelection = async (option: ModelPickerOption): Promise<string | null> => {
    if (!editingPurpose) throw new Error('a binding is always edited for a purpose')
    if (!option.modelCatalogId) {
      const listed = discovered?.find((model) => model.modelName === option.modelName)
      const created = await mutations.modelCreate.mutateAsync({
        providerCatalogId: selectedAccount?.providerId ?? '',
        modelName: option.modelName,
        lifecycleState: 'active',
        allowedBindingPurposes: [editingPurpose],
        contextWindow: listed?.contextWindow ?? null,
        maxOutputTokens: listed?.maxOutputTokens ?? null,
        metadataJson: {
          observedInputModalities: listed?.inputModalities ?? [],
          ...(listed?.runtimeKind ? { runtimeKind: listed.runtimeKind } : {}),
        },
        pricing: listed?.pricing ?? null,
      })
      return created.id
    }
    if (option.note === 'adds_purpose') {
      // The list the dialog opened with may predate another operator's edit.
      // Extending a purpose rewrites every mutable field on the model, so the
      // write starts from a fresh read and repeats exactly what it holds. A
      // card with a different identity, a retired state, or an incomplete
      // limit or tariff is refused: a missing field is not the same as null,
      // and null clears the limit or tariff.
      const card = await fetchBindingModelCard({
        modelId: option.modelCatalogId,
        providerCatalogId: selectedAccount?.providerId ?? '',
        modelName: option.modelName,
      }).catch(() => null)
      if (!card) return null
      if (!card.purposes.includes(editingPurpose)) {
        await mutations.modelUpdate.mutateAsync({
          id: option.modelCatalogId,
          body: {
            lifecycleState: card.lifecycleState,
            allowedBindingPurposes: [...card.purposes, editingPurpose],
            contextWindow: card.contextWindow,
            maxOutputTokens: card.maxOutputTokens,
            pricing: card.pricing,
          },
        })
      }
    }
    return option.modelCatalogId
  }
  const bodyFromForm = () => {
    const extra = applyManagedReasoningMode(
      parseJsonObject(form.extraJson) ?? {},
      form.reasoningMode,
    )
    return {
      accountId: form.accountId,
      bindingState: form.state,
      systemPrompt: form.systemPrompt.trim() || undefined,
      temperature: form.temperature ? Number(form.temperature) : undefined,
      topP: form.topP ? Number(form.topP) : undefined,
      maxOutputTokensOverride: form.maxOutputTokens ? Number(form.maxOutputTokens) : undefined,
      ...(Object.keys(extra).length > 0 ? { extraParametersJson: extra } : {}),
    }
  }
  const save = async (event: FormEvent) => {
    event.preventDefault()
    if (!canSave || !editingPurpose) return
    setError('')
    setSaving(true)
    let savingBinding = false
    try {
      const parameters = bodyFromForm()
      const catalogId = await catalogIdForSelection(selectedOption)
      if (!catalogId) {
        setError(t('admin.aiPanel.messages.modelLoadFailed'))
        return
      }
      const body = { ...parameters, modelCatalogId: catalogId }
      savingBinding = true
      if (editingBindingId)
        await mutations.bindingUpdate.mutateAsync({ id: editingBindingId, body })
      else
        await mutations.bindingCreate.mutateAsync({
          ...scopeBody(selectedScope, scopeContext),
          bindingPurpose: editingPurpose,
          ...body,
        })
      toast.success(t('admin.aiPanel.messages.bindingSaved'))
      close()
    } catch (saveError) {
      const problem = getApiProblem(saveError)
      const reasoningPresent =
        form.reasoningMode !== '' ||
        form.reasoningStored.kind !== 'unset' ||
        reasoning.managedKeyTyped ||
        reasoning.rawConflict !== null
      // The server's reason is authoritative but internal prose; a reasoning
      // write the operator can act on gets a localized explanation instead.
      if (
        savingBinding &&
        reasoningPresent &&
        problem &&
        problem.status >= 400 &&
        problem.status < 500
      ) {
        setError(t('admin.aiPanel.reasoning.saveRejected'))
        return
      }
      setError(
        errorText(
          saveError,
          savingBinding
            ? t('admin.aiPanel.messages.bindingSaveFailed')
            : t('admin.aiPanel.messages.modelSaveFailed'),
          t,
        ),
      )
    } finally {
      setSaving(false)
    }
  }
  const unsetStoredReasoning = () => setForm({ ...form, reasoningStored: { kind: 'unset' } })
  const setPendingReasoning = (mode: ManagedReasoningMode) =>
    setForm({
      ...form,
      reasoningMode: mode,
      reasoningStored: { kind: 'unset' },
      reasoningTarget: mode === '' ? null : { accountId: form.accountId, modelId: form.modelId },
    })
  const unsetPendingReasoning = () => setPendingReasoning('')
  const removeConflictingParameter = (parameter: string) =>
    setForm({ ...form, extraJson: withoutExtraParameter(form.extraJson, parameter) })
  const removeManagedKeyFromRaw = () =>
    setForm({ ...form, extraJson: withoutManagedReasoningMode(form.extraJson).extraJson })
  const reset = async (binding: AIBinding) => {
    try {
      await mutations.bindingDelete.mutateAsync(binding.id)
      toast.success(t('admin.aiPanel.messages.overrideRemoved'))
    } catch (deleteError) {
      toast.error(
        errorText(deleteError, t('admin.aiPanel.messages.overrideRemoveFailed'), t, 'delete'),
      )
    }
  }
  const toggle = async (binding: AIBinding) => {
    try {
      await mutations.bindingUpdate.mutateAsync({
        id: binding.id,
        body: {
          accountId: binding.accountId,
          modelCatalogId: binding.modelCatalogId,
          bindingState: binding.state === 'active' ? 'disabled' : 'active',
          systemPrompt: binding.systemPrompt,
          temperature: binding.temperature,
          topP: binding.topP,
          maxOutputTokensOverride: binding.maxOutputTokens,
          extraParametersJson: binding.extraParams,
        },
      })
    } catch (toggleError) {
      toast.error(errorText(toggleError, t('admin.aiPanel.messages.bindingSaveFailed'), t))
    }
  }

  return (
    <>
      <Panel>
        <SettingsList label={t('admin.bindings')}>
          {BINDING_PURPOSES.map((purpose) => {
            const resolved = resolutionByPurpose.get(purpose) as BindingResolution
            const binding = resolved.effectiveBinding
            return (
              <SettingsListItem
                key={purpose}
                title={purposeLabel(purpose, t)}
                description={
                  <>
                    {binding?.state !== 'active' && (
                      <Badge tone="warning">
                        {bindingStateLabel(binding?.state ?? 'missing', t)}
                      </Badge>
                    )}
                    {resolved.sourceKind && (
                      <span>
                        {resolved.sourceKind === selectedScope
                          ? t('admin.aiPanel.localBinding')
                          : t('admin.aiPanel.inheritedBinding', {
                              scope: aiScopeLabel(resolved.sourceKind, t),
                            })}
                      </span>
                    )}
                  </>
                }
                summary={
                  <BindingRoute
                    resolved={resolved}
                    accounts={availableAccounts}
                    models={models}
                    compact
                  />
                }
                actions={
                  <Button size="sm" variant="ghost" onClick={() => open(purpose)}>
                    {resolved.localBinding || binding
                      ? t('common.edit')
                      : t('admin.aiPanel.actions.setDefault')}
                  </Button>
                }
              >
                <p>{purposeDescription(purpose, t)}</p>
                {resolved.localBinding && (
                  <div className="binding-settings">
                    <label className="check-field">
                      <Checkbox
                        checked={resolved.localBinding.state === 'active'}
                        disabled={mutations.bindingUpdate.isPending}
                        onCheckedChange={() => void toggle(resolved.localBinding as AIBinding)}
                      />
                      {t('admin.aiPanel.actions.toggleBinding')}
                    </label>
                    {selectedScope !== 'instance' && (
                      <ConfirmAction
                        key={resolved.localBinding.id}
                        action={t('admin.aiPanel.actions.resetInheritance')}
                        description={t('admin.aiPanel.dialogs.resetBindingDescription', {
                          purpose: purposeLabel(purpose, t),
                        })}
                        disabled={mutations.bindingDelete.isPending}
                        onConfirm={() => void reset(resolved.localBinding as AIBinding)}
                      />
                    )}
                  </div>
                )}
              </SettingsListItem>
            )
          })}
        </SettingsList>
      </Panel>
      <Modal
        open={Boolean(editingPurpose)}
        onOpenChange={(next) => !next && close()}
        dismissible={!saving}
        title={`${resolution?.localBinding ? t('common.edit') : t('admin.aiPanel.actions.override')} · ${editingPurpose ? purposeLabel(editingPurpose, t) : ''}`}
        description={
          editingPurpose ? purposeDescription(editingPurpose, t) : t('admin.inheritance')
        }
        wide
        footer={
          <>
            <Button type="button" disabled={saving} onClick={close}>
              {t('admin.cancel')}
            </Button>
            <Button
              variant="default"
              type="submit"
              form={formId}
              disabled={!canSave}
              aria-busy={saving}
            >
              {t('admin.save')}
            </Button>
          </>
        }
      >
        <form
          id={formId}
          className="ai-form ai-binding-form"
          onSubmit={(event) => void save(event)}
        >
          <div className="ai-binding-context">
            <Badge>{aiScopeLabel(selectedScope, t)}</Badge>
            {resolution?.sourceKind && resolution.sourceKind !== selectedScope && (
              <span>
                {t('admin.aiPanel.inheritedFrom', {
                  scope: aiScopeLabel(resolution.sourceKind, t),
                })}
              </span>
            )}
            {resolution && resolution.sourceKind !== selectedScope && (
              <BindingRoute resolved={resolution} accounts={availableAccounts} models={models} />
            )}
          </div>
          <DataBoundary
            loading={loading}
            error={unavailable}
            errorTitle={t('admin.aiPanel.messages.bindingLoadFailed')}
            onRetry={() => void detail.refetch()}
          >
            <div className="field-grid" inert={saving}>
              <Field
                className="field--wide"
                label={t('admin.aiPanel.fields.account')}
                required
                description={
                  selectedAccount?.provider?.capabilities?.decision === 'supported' &&
                  editingPurpose !== null &&
                  isDecisionBindingPurpose(editingPurpose) &&
                  t('admin.aiPanel.messages.decisionBindingNotice')
                }
              >
                {(control) => (
                  <Select
                    {...control}
                    value={form.accountId}
                    options={[
                      { value: '', label: t('admin.aiPanel.placeholders.selectAccount') },
                      ...availableAccounts
                        .filter(
                          (entry) =>
                            entry.state === 'active' &&
                            providerServesPurpose(entry.provider, editingPurpose),
                        )
                        .map((entry) => ({
                          value: entry.id,
                          label: `${entry.label} · ${aiScopeLabel(entry.scopeKind, t)}`,
                        })),
                    ]}
                    onValueChange={(accountId) => {
                      const account = availableAccounts.find((entry) => entry.id === accountId)
                      const decisionOnly = account?.provider?.capabilities?.decision === 'supported'
                      setForm({
                        ...form,
                        accountId,
                        modelId: '',
                        reasoningTarget: null,
                        ...(decisionOnly ? { state: 'disabled' } : {}),
                      })
                    }}
                  />
                )}
              </Field>
              {selectedAccount && (
                <div className="field--wide binding-model">
                  {availableModels.isError && (
                    <ErrorState
                      title={t('admin.aiPanel.messages.providerModelsUnavailable')}
                      onRetry={() => void availableModels.refetch()}
                      retrying={availableModels.isFetching}
                    />
                  )}
                  {availableModels.isFetching &&
                    !availableModels.isError &&
                    options.length === 0 && (
                      <LoadingState label={t('admin.aiPanel.messages.loadingProviderModels')} />
                    )}
                  {(options.length > 0 ||
                    (!availableModels.isError && !availableModels.isFetching)) && (
                    <ModelPickerField
                      key={selectedAccount.id}
                      options={options}
                      value={form.modelId}
                      onChange={(key) =>
                        setForm({
                          ...form,
                          modelId: key,
                          reasoningTarget: form.modelId === key ? form.reasoningTarget : null,
                        })
                      }
                    />
                  )}
                  <ModelFieldHints
                    noCompatibleModels={
                      options.length > 0 &&
                      selectableOptions.length === 0 &&
                      !availableModels.isFetching &&
                      !availableModels.isError
                    }
                    selectedNote={selectedOption?.note}
                    selectedPriceMissing={!selectedOption?.price}
                    selectedUnavailable={selectedUnavailable}
                  />
                </div>
              )}
              <details
                className="ai-binding-parameters field--wide"
                open={reasoning.blocked || undefined}
              >
                <summary>{t('admin.aiPanel.fields.modelParameters')}</summary>
                <div className="field-grid">
                  {(['temperature', 'topP'] as const).map((field) => (
                    <TextField
                      key={field}
                      label={t(`admin.${field}`)}
                      type="number"
                      step="0.1"
                      value={form[field]}
                      onChange={(event) => setForm({ ...form, [field]: event.target.value })}
                    />
                  ))}
                  <TextField
                    label={t('admin.maxOutputTokens')}
                    type="number"
                    min="0"
                    value={form.maxOutputTokens}
                    onChange={(event) => setForm({ ...form, maxOutputTokens: event.target.value })}
                  />
                  {reasoning.show && (
                    <ReasoningField
                      journal={reasoning}
                      mode={form.reasoningMode}
                      onSelectMode={setPendingReasoning}
                      onConfirm={() => setPendingReasoning(form.reasoningMode)}
                      onUnsetStored={unsetStoredReasoning}
                      onUnsetPending={unsetPendingReasoning}
                      onRemoveConflict={removeConflictingParameter}
                      onRemoveManagedKey={removeManagedKeyFromRaw}
                    />
                  )}
                  {selectedAccount?.provider?.capabilities?.flexTier === 'supported' && (
                    <Field
                      label={t('admin.aiPanel.fields.serviceTier')}
                      description={t('admin.aiPanel.requestTuning.tierHint')}
                    >
                      {(control) => (
                        <Select
                          {...control}
                          value={serviceTier ?? ''}
                          disabled={serviceTier === null}
                          options={[
                            { value: '', label: t('admin.aiPanel.requestTuning.tier.standard') },
                            ...SERVICE_TIERS.map((tier) => ({
                              value: tier,
                              label: t(`admin.aiPanel.requestTuning.tier.${tier}`),
                            })),
                          ]}
                          onValueChange={(tier) =>
                            setForm({
                              ...form,
                              extraJson: withRequestTuning(form.extraJson, 'serviceTier', tier),
                            })
                          }
                        />
                      )}
                    </Field>
                  )}
                  <Field label={t('admin.status')}>
                    {(control) => (
                      <Select<AIBindingState>
                        {...control}
                        value={form.state}
                        options={(['active', 'disabled'] as const).map((state) => ({
                          value: state,
                          label: bindingStateLabel(state, t),
                        }))}
                        onValueChange={(state) => setForm({ ...form, state })}
                      />
                    )}
                  </Field>
                  <Field className="field--wide" label={t('admin.aiPanel.fields.systemPrompt')}>
                    {(control) => (
                      <Textarea
                        {...control}
                        value={form.systemPrompt}
                        onChange={(event) => setForm({ ...form, systemPrompt: event.target.value })}
                      />
                    )}
                  </Field>
                  <Field
                    className="field--wide"
                    label={t('admin.aiPanel.fields.extraParametersJson')}
                    description={t('admin.aiPanel.notices.promptCache')}
                  >
                    {(control) => (
                      <Textarea
                        {...control}
                        className="code-input"
                        value={form.extraJson}
                        onChange={(event) => setForm({ ...form, extraJson: event.target.value })}
                      />
                    )}
                  </Field>
                </div>
              </details>
            </div>
            {error && (
              <p className="ai-inline-error" role="alert">
                {error}
              </p>
            )}
            {editingBindingId && <ValidationHistory bindingId={editingBindingId} />}
          </DataBoundary>
        </form>
      </Modal>
    </>
  )
}

function ModelFieldHints({
  noCompatibleModels,
  selectedNote,
  selectedPriceMissing,
  selectedUnavailable,
}: Readonly<{
  noCompatibleModels: boolean
  selectedNote: ModelPickerOption['note'] | undefined
  selectedPriceMissing: boolean
  selectedUnavailable: boolean
}>) {
  const { t } = useTranslation()
  return (
    <>
      {noCompatibleModels && <small>{t('admin.aiPanel.messages.noModelServesPurpose')}</small>}
      {selectedNote === 'not_in_catalog' && (
        <small>{t('admin.aiPanel.messages.modelWillBeAdded')}</small>
      )}
      {selectedNote === 'not_in_catalog' && selectedPriceMissing && (
        <small>{t('admin.aiPanel.messages.modelHasNoPublishedPrice')}</small>
      )}
      {selectedUnavailable && <small>{t('admin.aiPanel.messages.selectedModelUnavailable')}</small>}
    </>
  )
}
