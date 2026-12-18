import { Plus } from 'lucide-react'
import { Field, Select, TextField } from '@/components/ui'
import { useEffect, useId, useState, type FormEvent } from 'react'
import { useTranslation } from 'react-i18next'
import { toast } from 'sonner'

import { providerModeLabel } from '@/shared/lib/enumLabels'
import type { AIAccount, AIProvider, AIScopeKind } from '@/shared/types'
import {
  Badge,
  Button,
  ConfirmAction,
  Modal,
  Panel,
  SettingsList,
  SettingsListItem,
} from '@/shared/ui'
import type { AiScopeContext } from '../model/aiConfig'
import { accountStateLabel } from '../model/aiConfig'
import { DataBoundary } from './common'
import { useAccountDetail, useAiAdminMutations } from './api'
import {
  editorRecord,
  errorText,
  isProviderSelectableForAccount,
  providerBaseUrlIsEditable,
  providerSelectLabel,
  scopeBody,
} from './utils'
import { aiScopeLabel } from './labels'

export type AccountInput = {
  providerId: string
  label: string
  apiKey: string
  baseUrl: string
}

type AccountForm = AccountInput & {
  credentialState: 'active' | 'invalid' | 'revoked'
  expectedUpdatedAt: string
}

const EMPTY_FORM: AccountForm = {
  providerId: '',
  label: '',
  apiKey: '',
  baseUrl: '',
  credentialState: 'active',
  expectedUpdatedAt: '',
}

function accountForm(account: AIAccount): AccountForm {
  return {
    providerId: account.providerId,
    label: account.label,
    apiKey: '',
    baseUrl: account.baseUrl ?? account.provider?.defaultBaseUrl ?? '',
    credentialState: account.state === 'unchecked' ? 'active' : account.state,
    expectedUpdatedAt: account.updatedAt,
  }
}

function isAccountLocalToScope(
  account: AIAccount,
  selectedScope: AIScopeKind,
  scopeContext: AiScopeContext,
) {
  if (account.scopeKind !== selectedScope) return false
  if (selectedScope === 'instance') return true
  if (selectedScope === 'workspace') {
    return Boolean(scopeContext.workspaceId) && account.workspaceId === scopeContext.workspaceId
  }
  return (
    Boolean(scopeContext.libraryId) &&
    account.libraryId === scopeContext.libraryId &&
    (!scopeContext.workspaceId || account.workspaceId === scopeContext.workspaceId)
  )
}

// An account is green only while it is active; `invalid` means the credential
// was rejected, and every other state (pending, disabled) is simply not in use.
function accountStateTone(state: AIAccount['state']): string {
  if (state === 'active') return 'ready'
  if (state === 'invalid') return 'failed'
  return 'neutral'
}

export function AccountFields({
  providers,
  form,
  editing = false,
  onChange,
}: Readonly<{
  providers: AIProvider[]
  form: AccountInput
  editing?: boolean
  onChange: (patch: Partial<AccountInput>) => void
}>) {
  const { t } = useTranslation()
  const selected = providers.find((provider) => provider.id === form.providerId)
  return (
    <>
      <Field className="field--wide" label={t('admin.provider')} required>
        {(control) => (
          <Select
            {...control}
            disabled={editing}
            value={form.providerId}
            placeholder={t('admin.selectProvider')}
            onValueChange={(providerId) => {
              const provider = providers.find((entry) => entry.id === providerId)
              onChange({ providerId, apiKey: '', baseUrl: provider?.defaultBaseUrl ?? '' })
            }}
            options={providers
              .filter(
                (provider) =>
                  isProviderSelectableForAccount(provider.lifecycleState) ||
                  (editing && provider.id === form.providerId),
              )
              .map((provider) => ({
                value: provider.id,
                label: providerSelectLabel(provider, t),
              }))}
          />
        )}
      </Field>
      <TextField
        fieldClassName="field--wide"
        label={t('admin.label')}
        required
        value={form.label}
        onChange={(event) => onChange({ label: event.target.value })}
      />
      {selected && (
        <CredentialFields form={form} provider={selected} editing={editing} onChange={onChange} />
      )}
    </>
  )
}

function CredentialFields({
  form,
  provider,
  editing,
  onChange,
}: Readonly<{
  form: AccountInput
  provider: AIProvider
  editing: boolean
  onChange: (patch: Partial<AccountInput>) => void
}>) {
  const { t } = useTranslation()
  const policy = provider.credentialPolicy
  const editableBaseUrl = providerBaseUrlIsEditable(provider)
  const baseUrlProtocol = provider.baseUrlPolicy.requireHttps ? 'HTTPS' : 'HTTP'
  const showBaseUrl = policy.baseUrlMode !== 'fixed' || Boolean(provider.defaultBaseUrl)
  return (
    <>
      <TextField
        label={policy.apiKeyRequired ? t('admin.apiKey') : t('admin.aiPanel.fields.tokenOptional')}
        description={providerModeLabel(policy.validationMode, t)}
        type="password"
        autoComplete="off"
        required={!editing && policy.apiKeyRequired}
        value={form.apiKey}
        placeholder={
          editing
            ? t('admin.aiPanel.placeholders.keepSecret')
            : t('admin.aiPanel.placeholders.providerToken')
        }
        onChange={(event) => onChange({ apiKey: event.target.value })}
      />
      {showBaseUrl && (
        <TextField
          label={
            policy.baseUrlRequired
              ? t('admin.aiPanel.fields.baseUrl')
              : t('admin.aiPanel.fields.baseUrlOptional')
          }
          description={
            !editableBaseUrl
              ? t('admin.aiPanel.fields.fixedBaseUrlHint')
              : provider.baseUrlPolicy.allowPrivateNetwork
                ? t('admin.aiPanel.baseUrl.private', { protocol: baseUrlProtocol })
                : t('admin.aiPanel.baseUrl.public', { protocol: baseUrlProtocol })
          }
          type="url"
          required={policy.baseUrlRequired && editableBaseUrl}
          disabled={!editableBaseUrl}
          value={editableBaseUrl ? form.baseUrl : (provider.defaultBaseUrl ?? '')}
          onChange={(event) => onChange({ baseUrl: event.target.value })}
        />
      )}
      {Object.keys(provider.uiHints).length > 0 && (
        <details className="field field--wide aicfg-technical-details">
          <summary>{t('admin.aiPanel.technicalDetails')}</summary>
          <code>{JSON.stringify(provider.uiHints, null, 2)}</code>
        </details>
      )}
    </>
  )
}

export function AccountsSection({
  selectedScope,
  scopeContext,
  accounts,
  providers,
  requestCreate = 0,
  onCreateRequestConsumed,
}: Readonly<{
  selectedScope: AIScopeKind
  scopeContext: AiScopeContext
  accounts: AIAccount[]
  providers: AIProvider[]
  requestCreate?: number
  onCreateRequestConsumed?: () => void
}>) {
  const { t } = useTranslation()
  const mutations = useAiAdminMutations()
  const formId = useId()
  const [open, setOpen] = useState(requestCreate > 0)
  const [editingId, setEditingId] = useState<string | null>(null)
  const [formDraft, setFormDraft] = useState<Partial<AccountForm>>({})
  const [error, setError] = useState('')
  const detail = useAccountDetail(editingId, providers)
  const { record: authoritativeAccount, loading, unavailable } = editorRecord(editingId, detail)
  const form: AccountForm = {
    ...(authoritativeAccount ? accountForm(authoritativeAccount) : EMPTY_FORM),
    ...formDraft,
  }
  const selectedProvider = providers.find((provider) => provider.id === form.providerId)
  const scopeChanged =
    authoritativeAccount &&
    !isAccountLocalToScope(authoritativeAccount, selectedScope, scopeContext)
  const missingRevision = Boolean(editingId) && !form.expectedUpdatedAt
  const blocked =
    loading ||
    unavailable ||
    scopeChanged ||
    missingRevision ||
    mutations.accountCreate.isPending ||
    mutations.accountUpdate.isPending

  useEffect(() => {
    if (requestCreate <= 0) return
    onCreateRequestConsumed?.()
  }, [onCreateRequestConsumed, requestCreate])

  const close = () => {
    setOpen(false)
    setEditingId(null)
    setFormDraft({})
    setError('')
  }
  const edit = (account: AIAccount) => {
    setEditingId(account.id)
    setFormDraft({})
    setOpen(true)
  }
  const changeForm = (patch: Partial<AccountForm>) => {
    setFormDraft((draft) => ({
      ...draft,
      expectedUpdatedAt: draft.expectedUpdatedAt ?? form.expectedUpdatedAt,
      ...patch,
    }))
  }
  const save = async (event: FormEvent) => {
    event.preventDefault()
    if (blocked) return
    setError('')
    const provider = selectedProvider
    if (!provider || (!editingId && provider.lifecycleState !== 'active')) return
    const baseUrl = providerBaseUrlIsEditable(provider)
      ? form.baseUrl.trim() || undefined
      : undefined
    try {
      if (editingId) {
        await mutations.accountUpdate.mutateAsync({
          id: editingId,
          body: {
            label: form.label.trim(),
            credentialState: form.credentialState,
            apiKey: form.apiKey.trim() || undefined,
            baseUrl,
            expectedUpdatedAt: form.expectedUpdatedAt,
          },
        })
      } else {
        await mutations.accountCreate.mutateAsync({
          ...scopeBody(selectedScope, scopeContext),
          providerCatalogId: form.providerId,
          label: form.label.trim(),
          apiKey: form.apiKey.trim() || undefined,
          baseUrl,
        })
      }
      toast.success(t('admin.aiPanel.messages.accountSaved'))
      close()
    } catch (saveError) {
      setError(errorText(saveError, t('admin.aiPanel.messages.accountSaveFailed'), t))
    }
  }
  const remove = async (account: AIAccount) => {
    if (!isAccountLocalToScope(account, selectedScope, scopeContext)) {
      toast.error(t('admin.aiPanel.messages.accountMutationScopeChanged'))
      return
    }
    try {
      await mutations.accountDelete.mutateAsync(account.id)
    } catch (deleteError) {
      toast.error(
        errorText(deleteError, t('admin.aiPanel.messages.accountDeleteFailed'), t, 'delete'),
      )
    }
  }

  return (
    <Panel className="settings-list-section">
      <div className="panel-heading">
        <div>
          <h2>{t('admin.aiPanel.accountsTitle')}</h2>
          <p>{t('admin.aiPanel.accountsDescription')}</p>
        </div>
        <Button variant="default" onClick={() => setOpen(true)}>
          <Plus size={14} />
          {t('admin.addAccount')}
        </Button>
      </div>
      {accounts.length === 0 && (
        <div className="ai-empty">{t('admin.aiPanel.empty.noVisibleAccounts')}</div>
      )}
      <SettingsList label={t('admin.accounts')}>
        {accounts.map((account) => {
          const local = isAccountLocalToScope(account, selectedScope, scopeContext)
          return (
            <SettingsListItem
              key={account.id}
              title={account.label}
              description={account.providerName}
              summary={
                <>
                  <Badge tone={accountStateTone(account.state)}>
                    {accountStateLabel(account.state, t)}
                  </Badge>
                  <span>
                    {local
                      ? aiScopeLabel(account.scopeKind, t)
                      : t('admin.aiPanel.inheritedAccountReadOnly', {
                          scope: aiScopeLabel(account.scopeKind, t),
                        })}
                  </span>
                </>
              }
              actions={
                local && (
                  <Button
                    size="sm"
                    variant="ghost"
                    aria-label={`${t('admin.edit')}: ${account.label}`}
                    onClick={() => edit(account)}
                  >
                    {t('common.edit')}
                  </Button>
                )
              }
            >
              <dl className="ai-record-facts">
                <div>
                  <dt>{t('admin.aiPanel.fields.baseUrl')}</dt>
                  <dd>{account.baseUrl ?? account.provider?.defaultBaseUrl ?? '—'}</dd>
                </div>
                <div>
                  <dt>{t('admin.apiKey')}</dt>
                  <dd>{account.apiKeySummary || t('admin.aiPanel.tokenOptional')}</dd>
                </div>
              </dl>
              {local && (
                <ConfirmAction
                  action={t('common.delete')}
                  label={`${t('common.delete')}: ${account.label}`}
                  description={t('admin.aiPanel.dialogs.deleteAccountDescription', {
                    account: account.label,
                  })}
                  disabled={mutations.accountDelete.isPending}
                  onConfirm={() => void remove(account)}
                />
              )}
            </SettingsListItem>
          )
        })}
      </SettingsList>
      <Modal
        open={open}
        onOpenChange={(next) => !next && close()}
        title={
          editingId
            ? t('admin.aiPanel.dialogs.editAccountTitle')
            : t('admin.aiPanel.dialogs.addAccountTitle')
        }
        description={t('admin.aiPanel.dialogs.accountDescription')}
        footer={
          <>
            <Button type="button" onClick={close}>
              {t('admin.cancel')}
            </Button>
            <Button
              variant="default"
              type="submit"
              form={formId}
              disabled={
                !selectedProvider ||
                (!editingId && selectedProvider.lifecycleState !== 'active') ||
                blocked
              }
            >
              {t('admin.save')}
            </Button>
          </>
        }
      >
        <form id={formId} className="ai-form" onSubmit={(event) => void save(event)}>
          <DataBoundary
            loading={loading}
            error={unavailable || scopeChanged || missingRevision}
            errorTitle={
              scopeChanged
                ? t('admin.aiPanel.messages.accountMutationScopeChanged')
                : t('admin.aiPanel.messages.accountLoadFailed')
            }
            onRetry={() => void detail.refetch()}
          >
            <div className="field-grid">
              <AccountFields
                form={form}
                providers={providers}
                editing={Boolean(editingId)}
                onChange={changeForm}
              />
              {editingId && (
                <Field className="field--wide" label={t('admin.status')}>
                  {(control) => (
                    <Select
                      {...control}
                      value={form.credentialState}
                      onValueChange={(credentialState) => changeForm({ credentialState })}
                      options={(['active', 'invalid', 'revoked'] as const).map((state) => ({
                        value: state,
                        label: accountStateLabel(state, t),
                      }))}
                    />
                  )}
                </Field>
              )}
            </div>
            {error && (
              <p className="ai-inline-error" role="alert">
                {error}
              </p>
            )}
          </DataBoundary>
        </form>
      </Modal>
    </Panel>
  )
}
