import { CheckboxGroup, Field, Select, TextField } from '@/components/ui'
import { useId, useMemo, useRef, useState, type FormEvent, type RefObject } from 'react'
import { useQuery } from '@tanstack/react-query'
import {
  Building2,
  ExternalLink,
  Plus,
  RefreshCw,
  SearchX,
  Trash2,
  History,
  Pencil,
} from 'lucide-react'
import { useTranslation } from 'react-i18next'
import { toast } from 'sonner'
import { queries } from '@/shared/api'
import type {
  CreateSubscriptionRequest,
  SubscriptionResponse,
  UpdateSubscriptionRequest,
} from '@/shared/api/generated'
import { useApp } from '@/shared/contexts/app-context'
import {
  DataGrid,
  DEFAULT_GRID_PAGE_SIZE,
  GRID_PAGE_SIZES,
  GridCount,
  GridPagination,
  GridRowOpen,
  useDataGridState,
  useGridCursor,
  type GridColumn,
} from '@/shared/data-grid'
import { formatDate } from '@/shared/format'
import { deliveryStateLabel, webhookEventLabel } from '@/shared/lib/enumLabels'
import { screenPhase } from '@/shared/lib/screenPhase'
import {
  Badge,
  Button,
  ConfirmDialog,
  Drawer,
  ErrorState,
  IconButton,
  LoadingState,
  Modal,
  NoticeState,
  PageHeader,
} from '@/shared/ui'
import { useLibraryPicker } from './api/useLibraryPicker'
import {
  useWebhookDeletion,
  useWebhookDetail,
  useWebhookMutations,
  useWebhookSubscriptions,
} from './api/webhooks'
import {
  DELIVERY_STATES,
  WEBHOOK_EVENT_TYPES,
  customHeadersBody,
  emptyWebhookForm,
  deliveryTone,
  mapWebhookDelivery,
  validateWebhookForm,
  webhookStatus,
  WEBHOOK_STATUS_TONE,
  type WebhookStatus,
  type DeliveryState,
  type WebhookForm,
  type WebhookFormErrors,
} from './model/webhookModel'
import { useAdminBreadcrumb } from './useAdminBreadcrumb'

const WEBHOOK_STATUS_LABEL_KEY: Readonly<Record<WebhookStatus, string>> = {
  active: 'common.active',
  draining: 'admin.draining',
  pending: 'admin.webhooks.deletionPending',
  paused: 'common.paused',
}

function WebhookLibraryField({
  picker,
  libraryId,
  selectable,
  missingLibrary,
  invalidLibrary,
  onBlur,
  onChange,
}: Readonly<{
  picker: ReturnType<typeof useLibraryPicker>
  libraryId: string
  selectable: boolean
  missingLibrary: boolean
  invalidLibrary: boolean
  onBlur: () => void
  onChange: (libraryId: string) => void
}>) {
  const { t } = useTranslation()
  if (picker.failed) {
    return (
      <ErrorState
        title={t('admin.libraries.loadFailed')}
        onRetry={() => void picker.query.refetch()}
        retrying={picker.query.isFetching}
      />
    )
  }
  if (!picker.complete) return <LoadingState />
  const error = missingLibrary
    ? t('admin.access.libraryUnavailable')
    : invalidLibrary && t('admin.webhooks.libraryRequired')
  return (
    <Field label={t('common.library')} required error={error}>
      {(control) => (
        <Select
          {...control}
          value={selectable ? libraryId : ''}
          disabled={!picker.options.length}
          pending={picker.query.isFetching}
          placeholder={
            picker.options.length ? t('admin.webhooks.selectLibrary') : t('shell.noLibraries')
          }
          options={picker.options}
          onBlur={onBlur}
          onValueChange={onChange}
        />
      )}
    </Field>
  )
}

function WebhookCustomHeadersFieldset({
  editing,
  headers,
  invalidHeaders,
  headersErrorId,
  addHeader,
  onVisit,
  onUpdateField,
  onDelete,
  onAdd,
}: Readonly<{
  editing: boolean
  headers: WebhookForm['customHeaders']
  invalidHeaders: boolean
  headersErrorId: string
  addHeader: RefObject<HTMLButtonElement | null>
  onVisit: () => void
  onUpdateField: (id: string, field: 'name' | 'value', value: string) => void
  onDelete: (id: string) => void
  onAdd: () => void
}>) {
  const { t } = useTranslation()
  return (
    <fieldset
      className="field--wide field-group"
      aria-describedby={invalidHeaders ? headersErrorId : undefined}
    >
      <legend>{t('admin.customHeaders')}</legend>
      {editing && (
        <div className="pui-field__description">{t('admin.webhooks.writeOnlyHeaders')}</div>
      )}
      {headers.map((header) => (
        <div
          className="header-editor"
          key={header.id}
          onBlur={(event) => {
            if (!event.currentTarget.contains(event.relatedTarget)) onVisit()
          }}
        >
          {(['name', 'value'] as const).map((field) => (
            <TextField
              key={field}
              label={
                field === 'name' ? t('admin.webhooks.headerName') : t('admin.webhooks.headerValue')
              }
              value={header[field]}
              autoFocus={field === 'name'}
              autoComplete="off"
              aria-invalid={invalidHeaders && !header[field].trim()}
              onChange={(event) => onUpdateField(header.id, field, event.target.value)}
            />
          ))}
          <Button
            size="sm"
            onClick={() => {
              onDelete(header.id)
              addHeader.current?.focus()
            }}
          >
            {t('common.delete')}
          </Button>
        </div>
      ))}
      <Button ref={addHeader} size="sm" disabled={headers.length >= 32} onClick={onAdd}>
        <Plus size={13} />
        {t('admin.webhooks.addHeader')}
      </Button>
      {invalidHeaders && (
        <div className="pui-field__error" role="alert" id={headersErrorId}>
          {t('admin.webhooks.headersInvalid')}
        </div>
      )}
    </fieldset>
  )
}

function isWebhookFormChanged(editing: boolean, form: WebhookForm, initialForm: WebhookForm) {
  if (!editing) return true
  return (
    form.displayName.trim() !== initialForm.displayName ||
    form.targetUrl !== initialForm.targetUrl ||
    form.active !== initialForm.active ||
    form.eventTypes.length !== initialForm.eventTypes.length ||
    form.eventTypes.some((event) => !initialForm.eventTypes.includes(event)) ||
    Boolean(form.secret || form.customHeaders.length)
  )
}

function buildWebhookInitialForm(
  subscription: ReturnType<typeof useWebhookDetail>['data'],
): WebhookForm {
  if (!subscription) return emptyWebhookForm()
  return {
    ...emptyWebhookForm(),
    active: subscription.active,
    displayName: subscription.displayName,
    eventTypes: subscription.eventTypes,
    libraryId: subscription.libraryId ?? '',
    scope: subscription.libraryId ? 'library' : 'workspace',
    targetUrl: subscription.targetUrl,
  }
}

function buildUpdateWebhookBody(
  form: WebhookForm,
  headers: Record<string, string> | undefined,
): UpdateSubscriptionRequest {
  return {
    active: form.active,
    displayName: form.displayName.trim(),
    eventTypes: form.eventTypes,
    targetUrl: form.targetUrl,
    ...(form.secret ? { secret: form.secret } : {}),
    ...(headers ? { customHeaders: headers } : {}),
  }
}

function buildCreateWebhookBody(
  form: WebhookForm,
  headers: Record<string, string> | undefined,
): CreateSubscriptionRequest {
  return {
    displayName: form.displayName.trim(),
    targetUrl: form.targetUrl,
    eventTypes: form.eventTypes,
    secret: form.secret,
    ...(form.scope === 'library' ? { libraryId: form.libraryId } : {}),
    ...(headers ? { customHeaders: headers } : {}),
  }
}

function WebhookEditorFooter({
  editing,
  formId,
  isError,
  onClose,
  pending,
  valid,
}: Readonly<{
  editing: boolean
  formId: string
  isError: boolean
  onClose: () => void
  pending: boolean
  valid: boolean
}>) {
  const { t } = useTranslation()
  return (
    <>
      {isError && (
        <span className="pui-field__error basis-full" role="alert">
          {t(editing ? 'admin.webhooks.updateFailed' : 'admin.webhooks.createFailed')}
        </span>
      )}
      <Button disabled={pending} onClick={onClose}>
        {t('common.cancel')}
      </Button>
      <Button
        type="submit"
        form={formId}
        variant="default"
        disabled={!valid}
        aria-disabled={pending}
        aria-busy={pending}
      >
        {pending ? t('admin.saving') : t('common.save')}
      </Button>
    </>
  )
}

function WebhookScopeField({
  editing,
  form,
  libraries,
  onScopeChange,
}: Readonly<{
  editing: boolean
  form: WebhookForm
  libraries: ReadonlyArray<{ id: string; name: string }>
  onScopeChange: (scope: WebhookForm['scope']) => void
}>) {
  const { t } = useTranslation()
  if (editing) {
    const scopeValue =
      form.scope === 'library'
        ? (libraries.find(({ id }) => id === form.libraryId)?.name ?? t('common.library'))
        : t('admin.webhooks.entireWorkspace')
    return <TextField readOnly label={t('common.scope')} value={scopeValue} />
  }
  return (
    <Field label={t('common.scope')}>
      {(control) => (
        <Select<WebhookForm['scope']>
          {...control}
          value={form.scope}
          options={[
            { value: 'workspace', label: t('admin.webhooks.entireWorkspace') },
            { value: 'library', label: t('common.library') },
          ]}
          onValueChange={onScopeChange}
        />
      )}
    </Field>
  )
}

function WebhookEditor({
  fallbackFocus,
  onClose,
  pendingDeletion,
  subscriptionId,
  workspaceId,
}: Readonly<{
  fallbackFocus: () => HTMLElement | null
  onClose: () => void
  pendingDeletion: string | undefined
  subscriptionId: string | null
  workspaceId: string
}>) {
  const { t } = useTranslation()
  const { libraries } = useApp()
  const formId = useId()
  const headersErrorId = useId()
  const addHeader = useRef<HTMLButtonElement>(null)
  const { createWebhook, updateWebhook } = useWebhookMutations(workspaceId)
  const [formDraft, setFormDraft] = useState<WebhookForm | null>(null)
  const editing = subscriptionId !== null
  const detailQuery = useWebhookDetail(workspaceId, subscriptionId)
  const deleting =
    pendingDeletion ??
    (detailQuery.data?.deletionPending ? detailQuery.data.displayName : undefined)
  const chooseLibrary = !editing && formDraft?.scope === 'library'
  const picker = useLibraryPicker(workspaceId, chooseLibrary)
  const detailPhase = screenPhase({
    loading: editing && detailQuery.isFetching,
    failed:
      editing &&
      (!detailQuery.isSuccess || !detailQuery.isFetchedAfterMount || detailQuery.isPaused),
  })
  const initialForm = useMemo<WebhookForm>(
    () => buildWebhookInitialForm(detailQuery.data),
    [detailQuery.data],
  )
  const form = formDraft ?? initialForm
  const mutation = editing ? updateWebhook : createWebhook
  const updateForm = (update: (current: WebhookForm) => WebhookForm) => {
    if (mutation.isError) mutation.reset()
    setFormDraft((current) => update(current ?? initialForm))
  }
  const pending = mutation.isPending
  const selectable = picker.options.some(({ value }) => value === form.libraryId)
  const missingLibrary = Boolean(
    chooseLibrary && form.libraryId && picker.query.isSuccess && !selectable,
  )
  const errors = validateWebhookForm(form, { requireSecret: !editing })
  const changed = isWebhookFormChanged(editing, form, initialForm)
  const valid =
    !deleting &&
    detailPhase === 'ready' &&
    changed &&
    !Object.keys(errors).length &&
    (!chooseLibrary || (picker.ready && selectable))
  const [visited, setVisited] = useState<Partial<Record<keyof WebhookFormErrors, boolean>>>({})
  const invalid = (field: keyof WebhookFormErrors) => Boolean(visited[field] && errors[field])
  const visit = (field: keyof WebhookFormErrors) =>
    setVisited((seen) => ({ ...seen, [field]: true }))
  const updateCustomHeaderField = (id: string, field: 'name' | 'value', value: string) =>
    updateForm((current) => ({
      ...current,
      customHeaders: current.customHeaders.map((candidate) =>
        candidate.id === id ? { ...candidate, [field]: value } : candidate,
      ),
    }))
  const deleteCustomHeader = (id: string) =>
    updateForm((current) => ({
      ...current,
      customHeaders: current.customHeaders.filter((candidate) => candidate.id !== id),
    }))
  const addCustomHeader = () => {
    const id = crypto.randomUUID()
    updateForm((current) => ({
      ...current,
      customHeaders: [...current.customHeaders, { id, name: '', value: '' }],
    }))
  }

  const save = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault()
    if (!valid || pending) return
    const headers = customHeadersBody(form.customHeaders)
    const onSuccess = () => {
      toast.success(t(editing ? 'admin.webhooks.updated' : 'admin.webhooks.created'))
      onClose()
    }
    if (editing && subscriptionId) {
      updateWebhook.mutate(
        { subscriptionId, body: buildUpdateWebhookBody(form, headers) },
        { onSuccess },
      )
      return
    }
    createWebhook.mutate({ body: buildCreateWebhookBody(form, headers) }, { onSuccess })
  }

  if (deleting) {
    return (
      <Modal
        open
        onOpenChange={onClose}
        fallbackFocus={fallbackFocus}
        title={t('admin.webhooks.deletionPending')}
        description={t('admin.webhooks.editBlocked', { name: deleting })}
      />
    )
  }

  return (
    <Modal
      open
      onOpenChange={onClose}
      fallbackFocus={fallbackFocus}
      dismissible={!pending}
      title={t(editing ? 'admin.webhooks.editAction' : 'admin.webhooks.createAction')}
      wide
      footer={
        <WebhookEditorFooter
          editing={editing}
          formId={formId}
          isError={mutation.isError}
          onClose={onClose}
          pending={pending}
          valid={valid}
        />
      }
    >
      {detailPhase === 'loading' && <LoadingState />}
      {detailPhase === 'error' && (
        <ErrorState
          title={t('admin.webhooks.detailFailed')}
          onRetry={() => void detailQuery.refetch()}
          retrying={detailQuery.isFetching}
        />
      )}
      {detailPhase === 'ready' && (
        <form className="field-grid" id={formId} onSubmit={save} inert={pending}>
          <TextField
            label={t('common.name')}
            value={form.displayName}
            maxLength={128}
            required
            error={invalid('displayName') && t('admin.webhooks.nameInvalid')}
            onBlur={() => visit('displayName')}
            onChange={(event) =>
              updateForm((current) => ({ ...current, displayName: event.target.value }))
            }
          />
          <TextField
            label={t('admin.targetUrl')}
            type="url"
            value={form.targetUrl}
            required
            error={invalid('targetUrl') && t('admin.webhooks.urlInvalid')}
            onBlur={() => visit('targetUrl')}
            onChange={(event) =>
              updateForm((current) => ({ ...current, targetUrl: event.target.value }))
            }
          />
          <WebhookScopeField
            editing={editing}
            form={form}
            libraries={libraries}
            onScopeChange={(scope) =>
              updateForm((current) => ({ ...current, scope, libraryId: '' }))
            }
          />
          {chooseLibrary && (
            <WebhookLibraryField
              picker={picker}
              libraryId={form.libraryId}
              selectable={selectable}
              missingLibrary={missingLibrary}
              invalidLibrary={invalid('libraryId')}
              onBlur={() => visit('libraryId')}
              onChange={(libraryId) => updateForm((current) => ({ ...current, libraryId }))}
            />
          )}
          {editing && (
            <Field label={t('common.status')}>
              {(control) => (
                <Select
                  {...control}
                  value={form.active ? 'active' : 'paused'}
                  options={[
                    { value: 'active', label: t('common.active') },
                    { value: 'paused', label: t('common.paused') },
                  ]}
                  onValueChange={(state) =>
                    updateForm((current) => ({ ...current, active: state === 'active' }))
                  }
                />
              )}
            </Field>
          )}
          <CheckboxGroup
            className="field--wide"
            label={t('admin.eventTypes')}
            required
            value={form.eventTypes}
            options={WEBHOOK_EVENT_TYPES.map((value) => ({
              value,
              label: webhookEventLabel(value, t),
            }))}
            onBlur={() => visit('eventTypes')}
            onValueChange={(eventTypes) => updateForm((current) => ({ ...current, eventTypes }))}
            error={invalid('eventTypes') && t('admin.webhooks.eventRequired')}
          />
          <TextField
            label={t('admin.secret')}
            fieldClassName="field--wide"
            type="password"
            autoComplete="new-password"
            value={form.secret}
            required={!editing}
            error={invalid('secret') && t('admin.webhooks.secretInvalid')}
            onBlur={() => visit('secret')}
            description={editing ? t('admin.webhooks.keepSecret') : t('admin.webhooks.secretHint')}
            onChange={(event) =>
              updateForm((current) => ({ ...current, secret: event.target.value }))
            }
          />
          <WebhookCustomHeadersFieldset
            editing={editing}
            headers={form.customHeaders}
            invalidHeaders={invalid('customHeaders')}
            headersErrorId={headersErrorId}
            addHeader={addHeader}
            onVisit={() => visit('customHeaders')}
            onUpdateField={updateCustomHeaderField}
            onDelete={deleteCustomHeader}
            onAdd={addCustomHeader}
          />
        </form>
      )}
    </Modal>
  )
}

function DeliveryDrawer({
  fallbackFocus,
  onClose,
  subscription,
}: Readonly<{
  fallbackFocus: () => HTMLElement | null
  onClose: () => void
  subscription: SubscriptionResponse
}>) {
  const { t } = useTranslation()
  const { locale } = useApp()
  const [state, setState] = useState<DeliveryState | 'all'>('all')
  const [pageSize, setPageSize] = useState(DEFAULT_GRID_PAGE_SIZE)
  const { cursor, navigation } = useGridCursor(JSON.stringify([subscription.id, state, pageSize]))
  const attemptsQuery = useQuery({
    ...queries.listWebhookDeliveryAttemptsOptions({
      path: { subscriptionId: subscription.id },
      query: { limit: pageSize, ...(cursor && { cursor }), ...(state === 'all' ? {} : { state }) },
    }),
    select: (page) => ({ ...page, items: page.items.map(mapWebhookDelivery) }),
  })
  const attempts = attemptsQuery.data?.items ?? []
  const page = navigation(attempts.length, attemptsQuery.data?.nextCursor)
  const deliveriesPhase = screenPhase({
    loading: attemptsQuery.isLoading,
    failed: attemptsQuery.isError || attemptsQuery.isPaused,
    empty: attempts.length === 0,
  })

  return (
    <Drawer
      open
      onOpenChange={onClose}
      fallbackFocus={fallbackFocus}
      title={`${t('admin.deliveries')} · ${subscription.displayName}`}
      footer={
        <GridPagination
          {...page}
          label={t('admin.deliveries')}
          total={null}
          pageSize={pageSize}
          pageSizeOptions={GRID_PAGE_SIZES}
          onPageSize={setPageSize}
          pending={attemptsQuery.isFetching}
        />
      }
    >
      <div className="toolbar delivery-filters">
        <Select<typeof state>
          aria-label={t('common.status')}
          value={state}
          options={[
            { value: 'all', label: t('common.all') },
            ...DELIVERY_STATES.map((value) => ({ value, label: deliveryStateLabel(value, t) })),
          ]}
          onValueChange={setState}
        />
        <IconButton
          label={t('common.refresh')}
          aria-disabled={attemptsQuery.isFetching}
          aria-busy={attemptsQuery.isFetching}
          onClick={() => !attemptsQuery.isFetching && void attemptsQuery.refetch()}
        >
          <RefreshCw size={14} />
        </IconButton>
        {deliveriesPhase === 'ready' && (page.canPrevious || page.canNext) && (
          <span className="data-grid__count" aria-live="polite">
            <GridCount total={null} shown={page.shown} />
          </span>
        )}
      </div>
      {deliveriesPhase === 'loading' && <LoadingState />}
      {deliveriesPhase === 'error' && (
        <ErrorState
          title={t('admin.webhooks.deliveriesFailed')}
          onRetry={() => void attemptsQuery.refetch()}
          retrying={attemptsQuery.isFetching}
        />
      )}
      {deliveriesPhase === 'empty' && (
        <NoticeState
          icon={<SearchX size={26} aria-hidden="true" />}
          title={t(
            state === 'all' ? 'admin.webhooks.noDeliveries' : 'admin.webhooks.noMatchingDeliveries',
          )}
        />
      )}
      {deliveriesPhase === 'ready' && (
        <div className="delivery-list">
          {attempts.map((delivery) => (
            <article key={delivery.id}>
              <div>
                <strong>{webhookEventLabel(delivery.eventType, t)}</strong>
                <small>
                  <span>{t('admin.webhooks.attempt', { number: delivery.attemptNumber })}</span>
                  <time dateTime={delivery.createdAt}>
                    {formatDate(delivery.createdAt, locale, {
                      dateStyle: 'short',
                      timeStyle: 'short',
                    })}
                  </time>
                </small>
              </div>
              <div className="delivery-result">
                <Badge tone={deliveryTone(delivery.deliveryState)}>
                  {deliveryStateLabel(delivery.deliveryState, t)}
                </Badge>
                {delivery.responseStatus ? <small>HTTP {delivery.responseStatus}</small> : null}
              </div>
              {(delivery.errorMessage || delivery.nextAttemptAt) && (
                <p>
                  {delivery.errorMessage}
                  {delivery.nextAttemptAt && (
                    <time dateTime={delivery.nextAttemptAt}>
                      {t('admin.webhooks.nextRetry', {
                        time: formatDate(delivery.nextAttemptAt, locale),
                      })}
                    </time>
                  )}
                </p>
              )}
            </article>
          ))}
        </div>
      )}
    </Drawer>
  )
}

export default function WebhooksAdmin() {
  const { activeWorkspace } = useApp()
  return <WorkspaceWebhooks key={activeWorkspace?.id} />
}

type WebhookRow = SubscriptionResponse & {
  status: WebhookStatus
  scopeValue: string
  scopeLabel: string
  scopeUnnamed?: boolean
  events: string
}

function WorkspaceWebhooks() {
  const { t } = useTranslation()
  const adminBreadcrumb = useAdminBreadcrumb()
  const { activeWorkspace, libraries, locale } = useApp()
  const workspaceId = activeWorkspace?.id ?? ''
  const { deleteWebhook, deletions } = useWebhookDeletion(workspaceId)
  const [editor, setEditor] = useState<string | null>(null)
  const [deliveries, setDeliveries] = useState<SubscriptionResponse | null>(null)
  const [deleteTarget, setDeleteTarget] = useState<WebhookRow | null>(null)
  const retrying = deleteTarget?.status === 'pending'
  const createRef = useRef<HTMLButtonElement>(null)
  const searchRef = useRef<HTMLInputElement>(null)
  const deletingRow = useRef<HTMLTableRowElement | null>(null)
  const focusList = () => searchRef.current ?? createRef.current
  const grid = useDataGridState()
  const subscriptionsQuery = useWebhookSubscriptions(workspaceId)
  const shellLibraryNames = useMemo(
    () => new Map(libraries.map((library) => [library.id, library.name])),
    [libraries],
  )
  const scopedLibraries = useMemo(
    () => subscriptionsQuery.data?.items ?? [],
    [subscriptionsQuery.data],
  )
  const shellNameCounts = new Map<string, Set<string>>()
  for (const hook of scopedLibraries) {
    const name = hook.libraryId ? shellLibraryNames.get(hook.libraryId) : undefined
    if (name && hook.libraryId) {
      const ids = shellNameCounts.get(name) ?? new Set<string>()
      ids.add(hook.libraryId)
      shellNameCounts.set(name, ids)
    }
  }
  // The shell carries a bounded sample. Read the authorised catalog only when
  // it cannot name a scoped library or when those names collide, so scope
  // labels stay complete and distinguishable without a request in the ordinary
  // case.
  const unknownLibrary = scopedLibraries.some(
    (hook) => hook.libraryId && !shellLibraryNames.has(hook.libraryId),
  )
  const duplicateShellName = [...shellNameCounts.values()].some((ids) => ids.size > 1)
  const libraryCatalog = useLibraryPicker(workspaceId, unknownLibrary || duplicateShellName)
  const libraryDetails = useMemo(() => {
    const details = new Map<string, { name: string; slug?: string }>()
    for (const [id, name] of shellLibraryNames) details.set(id, { name })
    if (!libraryCatalog.failed) {
      for (const [id, { displayName, slug }] of libraryCatalog.details) {
        details.set(id, { name: displayName, slug })
      }
    }
    return details
  }, [shellLibraryNames, libraryCatalog.failed, libraryCatalog.details])
  const subscriptions = useMemo<WebhookRow[]>(() => {
    const rows = scopedLibraries.map((hook) => {
      const detail = hook.libraryId ? libraryDetails.get(hook.libraryId) : undefined
      return {
        ...hook,
        status: webhookStatus(hook, deletions[hook.id]),
        scopeValue: hook.libraryId ?? workspaceId,
        scopeName: hook.libraryId
          ? (detail?.name ?? t('common.library'))
          : (activeWorkspace?.name ?? t('admin.webhooks.entireWorkspace')),
        scopeUnnamed: Boolean(hook.libraryId && !detail?.name),
        scopeSlug: hook.libraryId ? detail?.slug : undefined,
        events: hook.eventTypes.map((event) => webhookEventLabel(event, t)).join(', '),
      }
    })
    const nameCounts = new Map<string, Set<string>>()
    for (const row of rows) {
      const scopes = nameCounts.get(row.scopeName) ?? new Set<string>()
      scopes.add(`${row.libraryId ? 'library' : 'workspace'}:${row.scopeValue}`)
      nameCounts.set(row.scopeName, scopes)
    }
    return rows.map(({ scopeName, scopeSlug, scopeUnnamed, ...row }) => ({
      ...row,
      // A repeated name never merges two scopes: the allowed slug separates
      // named duplicates, and an unnamed library always shows its known
      // subscription id so the registry and filter never collapse it into the
      // generic "Library" label.
      scopeLabel: scopeUnnamed
        ? `${scopeName} · ${row.scopeValue}`
        : (nameCounts.get(scopeName)?.size ?? 0) > 1
          ? `${scopeName} · ${scopeSlug ?? row.scopeValue}`
          : scopeName,
    }))
  }, [scopedLibraries, deletions, workspaceId, libraryDetails, activeWorkspace, t])
  const columns = useMemo<GridColumn<WebhookRow>[]>(
    () => [
      {
        id: 'name',
        label: t('common.name'),
        value: (hook) => hook.displayName,
        searchText: (hook) => `${hook.displayName} ${hook.targetUrl}`,
        cell: (hook) => (
          <div className="cell-title">
            <GridRowOpen
              label={`${t('admin.deliveries')} · ${hook.displayName}`}
              hint={t('admin.deliveries')}
              onOpen={() => setDeliveries(hook)}
            >
              <History size={15} aria-hidden="true" />
              <strong>{hook.displayName}</strong>
            </GridRowOpen>
            <a className="webhook-url" href={hook.targetUrl} target="_blank" rel="noreferrer">
              {hook.targetUrl}
              <ExternalLink size={12} aria-hidden="true" />
            </a>
          </div>
        ),
      },
      {
        id: 'status',
        label: t('common.status'),
        value: (hook) => hook.status,
        displayText: (hook) => t(WEBHOOK_STATUS_LABEL_KEY[hook.status]),
        sortValue: (hook) => t(WEBHOOK_STATUS_LABEL_KEY[hook.status]),
        cell: (hook) => (
          <Badge tone={WEBHOOK_STATUS_TONE[hook.status]}>
            {t(WEBHOOK_STATUS_LABEL_KEY[hook.status])}
          </Badge>
        ),
      },
      { id: 'events', label: t('admin.eventTypes'), value: (hook) => hook.events },
      {
        id: 'scope',
        label: t('common.scope'),
        value: (hook) => hook.scopeValue,
        displayText: (hook) => hook.scopeLabel,
        sortValue: (hook) => hook.scopeLabel,
      },
      {
        id: 'created',
        label: t('common.created'),
        value: (hook) => Date.parse(hook.createdAt),
        displayText: (hook) => formatDate(hook.createdAt, locale, { dateStyle: 'medium' }),
      },
    ],
    [locale, t],
  )

  const confirmDelete = (hook: WebhookRow, row: HTMLTableRowElement | null = null) => {
    deleteWebhook.reset()
    deletingRow.current = row
    setDeleteTarget(hook)
  }
  const remove = () => {
    if (!deleteTarget || deleteWebhook.isPending) return
    const target = deleteTarget
    const notification = `webhook-delete-${target.id}`
    deleteWebhook.mutate(
      {
        subscriptionId: target.id,
        onDraining: () => {
          // The action column is now empty. Keep the name and status in view.
          deletingRow.current?.scrollIntoView?.({ inline: 'start', block: 'nearest' })
          setDeleteTarget(null)
          if (!retrying) toast.warning(t('admin.draining'), { id: notification })
        },
      },
      {
        onSuccess: () => {
          setDeleteTarget(null)
          toast.success(t('admin.webhooks.deleted'), { id: notification })
        },
        onError: () => toast.dismiss(notification),
      },
    )
  }

  if (!workspaceId) {
    return (
      <div>
        <PageHeader eyebrow={adminBreadcrumb} title={t('admin.webhooksTitle')} />
        <NoticeState
          icon={<Building2 size={26} aria-hidden="true" />}
          title={t('admin.webhooks.workspaceRequired')}
        />
      </div>
    )
  }

  return (
    <div className="table-page">
      <PageHeader
        eyebrow={adminBreadcrumb}
        title={t('admin.webhooksTitle')}
        actions={
          <Button ref={createRef} variant="default" onClick={() => setEditor('new')}>
            <Plus size={15} />
            {t('admin.webhooks.createAction')}
          </Button>
        }
      />
      {subscriptionsQuery.isSuccess &&
        subscriptions
          .filter((hook) => deletions[hook.id] === 'interrupted')
          .map((hook) => (
            <ErrorState
              key={hook.id}
              title={t('admin.webhooks.deleteInterrupted', { name: hook.displayName })}
              retryLabel={
                <>
                  {t('admin.webhooks.retryDelete')}{' '}
                  <span className="sr-only">{`· ${hook.displayName}`}</span>
                </>
              }
              onRetry={() => confirmDelete(hook)}
              retrying={deleteWebhook.isPending}
            />
          ))}
      <DataGrid
        rows={subscriptions}
        rowId={(hook) => hook.id}
        columns={columns}
        serviceColumns={[
          {
            id: 'actions',
            label: t('common.actions'),
            align: 'end',
            cell: (hook) => {
              if (deletions[hook.id]) return null
              if (hook.deletionPending) {
                return (
                  <Button
                    size="sm"
                    variant="outline"
                    disabled={deleteWebhook.isPending}
                    aria-label={`${t('admin.webhooks.retryDelete')} · ${hook.displayName}`}
                    onClick={(event) => confirmDelete(hook, event.currentTarget.closest('tr'))}
                  >
                    {t('admin.webhooks.retryDelete')}
                  </Button>
                )
              }
              return (
                <>
                  <IconButton
                    label={`${t('common.edit')} · ${hook.displayName}`}
                    onClick={() => setEditor(hook.id)}
                  >
                    <Pencil size={15} />
                  </IconButton>
                  <IconButton
                    label={`${t('common.delete')} · ${hook.displayName}`}
                    disabled={deleteWebhook.isPending}
                    onClick={(event) => confirmDelete(hook, event.currentTarget.closest('tr'))}
                  >
                    <Trash2 size={15} />
                  </IconButton>
                </>
              )
            },
          },
        ]}
        onOpenRow={setDeliveries}
        state={grid.state}
        onStateChange={grid.setState}
        ariaLabel={t('admin.webhooksTitle')}
        searchPlaceholder={t('admin.webhooks.searchPlaceholder')}
        searchRef={searchRef}
        emptyText={t('admin.webhooks.emptyTitle')}
        emptyDescription={t('admin.webhooks.emptyDescription')}
        noMatchText={t('admin.webhooks.noMatches')}
        pending={subscriptionsQuery.isPending}
        {...(subscriptionsQuery.isError
          ? {
              errorText: t('admin.webhooks.loadFailed'),
              onRetry: () => void subscriptionsQuery.refetch(),
            }
          : {})}
      />
      {editor && (
        <WebhookEditor
          fallbackFocus={focusList}
          pendingDeletion={
            subscriptions.find((hook) => hook.id === editor && hook.deletionPending)?.displayName
          }
          workspaceId={workspaceId}
          subscriptionId={editor === 'new' ? null : editor}
          onClose={() => setEditor(null)}
        />
      )}
      {deliveries && (
        <DeliveryDrawer
          fallbackFocus={focusList}
          subscription={deliveries}
          onClose={() => setDeliveries(null)}
        />
      )}
      {deleteTarget && (
        <ConfirmDialog
          label={t('admin.webhooks.deleteTitle')}
          action={retrying ? t('admin.webhooks.retryDelete') : t('common.delete')}
          description={t(
            retrying ? 'admin.webhooks.retryDescription' : 'admin.webhooks.deleteDescription',
            { name: deleteTarget.displayName },
          )}
          pending={deleteWebhook.isPending}
          error={deleteWebhook.isError ? t('admin.webhooks.deleteFailed') : undefined}
          fallbackFocus={() =>
            subscriptions.length > 1 ? (searchRef.current ?? createRef.current) : createRef.current
          }
          onClose={() => setDeleteTarget(null)}
          onConfirm={remove}
        />
      )}
    </div>
  )
}
