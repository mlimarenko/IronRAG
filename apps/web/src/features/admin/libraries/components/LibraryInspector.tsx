import { CheckboxField, Field, Select, Textarea, TextField } from '@/components/ui'
import { Download, FileText, LoaderCircle, Upload } from 'lucide-react'
import { useMemo, useState, type FormEvent } from 'react'
import { useTranslation } from 'react-i18next'
import { toast } from 'sonner'
import { LibraryBindingsLink } from '@/app/LibraryState'
import type { IngestJobListPageResponse, IngestJobResponse } from '@/shared/api/generated'
import { useDiscardChanges } from '@/shared/hooks/useDiscardChanges'
import { useFormErrors } from '@/shared/hooks/useFormErrors'
import { ruleText, validateWebRules, type WebRuleValues } from '@/shared/lib/webIngestPatterns'
import { WebIngestRuleFields } from '@/shared/WebIngestRuleFields'
import { humanizeToken, libraryLifecycleStateLabel } from '@/shared/lib/enumLabels'
import { Badge, Button, ErrorState, LoadingState, Modal } from '@/shared/ui'
import { useLibraryInspectorQueries } from '@/features/admin/libraries/api/useLibrariesAdmin'
import {
  adaptLibrarySettings,
  type AdminLibraryRow,
  type LibrarySettingsDraft,
} from '@/features/admin/libraries/model/librariesAdapter'

type LibraryInspectorProps = {
  row: AdminLibraryRow
  saving: boolean
  deletingId: string | null
  onClose: () => void
  fallbackFocus?: () => HTMLElement | null
  onOpenDocuments: (row: AdminLibraryRow) => Promise<void>
  onBackup: (row: AdminLibraryRow) => void
  onRestore: (row: AdminLibraryRow) => void
  onDelete: (row: AdminLibraryRow) => void
  onSave: (libraryId: string, draft: LibrarySettingsDraft) => Promise<void>
}

function latestConnectorJob(page: IngestJobListPageResponse | undefined): IngestJobResponse | null {
  return page?.items.find((item) => item.job.connector_id != null) ?? null
}

function connectorTimestamp(job: IngestJobResponse | null): string | null {
  if (!job) return null
  return job.latestAttempt?.finished_at ?? job.job.completed_at ?? job.job.queued_at
}

function healthTone(state: string | undefined): string {
  if (state === 'healthy') return 'ready'
  if (state === 'degraded') return 'failed'
  if (state === 'processing') return 'processing'
  return 'warning'
}

function ConnectorHealth({
  queries,
  locale,
}: Readonly<{
  queries: ReturnType<typeof useLibraryInspectorQueries>
  locale: string
}>) {
  const { t } = useTranslation()
  const latestSuccess = latestConnectorJob(queries.completedJobs.data)
  const latestFailure = latestConnectorJob(queries.failedJobs.data)
  const timestamp = connectorTimestamp(latestSuccess)
  const lastSync = timestamp ? new Date(timestamp).toLocaleString(locale) : null
  const connectorId = latestSuccess?.job.connector_id ?? latestFailure?.job.connector_id ?? null
  const degradedState = queries.state.data?.state?.degradedState
  const stateLabel = degradedState
    ? t(
        `admin.libraries.health.status${degradedState.charAt(0).toUpperCase()}${degradedState.slice(1)}`,
        { defaultValue: humanizeToken(degradedState) },
      )
    : t('admin.libraries.health.statusUnknown')
  const healthValue = (loading: boolean, error: boolean, value: string | number | null) => {
    if (loading) return t('common.loading')
    if (error || value == null) return t('common.notAvailable')
    return value
  }

  return (
    <div className="connector-health">
      <div>
        <Badge tone={healthTone(degradedState)}>{stateLabel}</Badge>
        <strong>{t('admin.libraries.health.title')}</strong>
      </div>
      <dl className="max-md:grid-cols-1!">
        <div>
          <dt>{t('admin.libraries.health.pendingJobs')}</dt>
          <dd>
            {healthValue(
              queries.queue.isLoading,
              queries.queue.isError,
              queries.queue.data?.summary?.total ?? null,
            )}
          </dd>
        </div>
        <div>
          <dt>{t('admin.libraries.health.failedDocuments')}</dt>
          <dd>
            {healthValue(
              queries.state.isLoading,
              queries.state.isError,
              queries.state.data?.state?.failedDocumentCount ?? null,
            )}
          </dd>
        </div>
        <div>
          <dt>{t('admin.libraries.health.lastSuccessfulSync')}</dt>
          <dd>
            {healthValue(queries.completedJobs.isLoading, queries.completedJobs.isError, lastSync)}
          </dd>
        </div>
        <div>
          <dt>{t('admin.libraries.snapshot.connectorId')}</dt>
          <dd>
            {healthValue(
              queries.completedJobs.isLoading || queries.failedJobs.isLoading,
              queries.completedJobs.isError && queries.failedJobs.isError,
              connectorId,
            )}
          </dd>
        </div>
      </dl>
    </div>
  )
}

type SettingsFields = {
  draft: Omit<LibrarySettingsDraft, 'webIngestPolicy'>
  values: WebRuleValues
}

function sameFields<T extends object>(a: T, b: T) {
  return (Object.keys(a) as (keyof T)[]).every((key) => a[key] === b[key])
}

function SettingsForm({
  formId,
  fields: { draft, values },
  policy,
  onChange,
  disabled,
  onSave,
}: Readonly<{
  formId: string
  fields: SettingsFields
  policy: LibrarySettingsDraft['webIngestPolicy']
  onChange: (fields: SettingsFields) => void
  disabled: boolean
  onSave: (draft: LibrarySettingsDraft) => Promise<void>
}>) {
  const { t } = useTranslation()
  const { rules, errors } = useMemo(() => validateWebRules(values, policy, true), [values, policy])
  const { form, showErrors, reportErrors } = useFormErrors()

  const patchDraft = <K extends keyof typeof draft>(key: K, value: (typeof draft)[K]) =>
    onChange({ draft: { ...draft, [key]: value }, values })

  const required = (key: 'displayName' | 'slug' | 'textSearchConfig') => (
    <TextField
      key={key}
      label={t(`admin.libraries.settings.${key}`)}
      value={draft[key]}
      required
      error={showErrors && !draft[key].trim() ? t('common.requiredField') : undefined}
      onChange={(event) => patchDraft(key, event.target.value)}
    />
  )

  const submit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault()
    if (
      !rules ||
      !draft.displayName.trim() ||
      !draft.slug.trim() ||
      !draft.textSearchConfig.trim()
    ) {
      return reportErrors()
    }
    void onSave({ ...draft, webIngestPolicy: rules })
  }

  return (
    <form
      ref={form}
      id={formId}
      className="library-settings-form"
      inert={disabled}
      noValidate
      onSubmit={submit}
    >
      <section>
        <h3>{t('admin.libraries.settings.catalogTitle')}</h3>
        <div className="field-grid">
          {required('displayName')}
          {required('slug')}
          <Field label={t('admin.libraries.settings.lifecycle')} className="field--wide">
            {(control) => (
              <Select
                {...control}
                value={draft.lifecycleState}
                options={(['active', 'archived'] as const).map((value) => ({
                  value,
                  label: libraryLifecycleStateLabel(value, t),
                }))}
                onValueChange={(value) => patchDraft('lifecycleState', value)}
              />
            )}
          </Field>
          {(['description', 'extractionPrompt'] as const).map((key) => (
            <Field key={key} label={t(`admin.libraries.settings.${key}`)}>
              {(control) => (
                <Textarea
                  {...control}
                  value={draft[key]}
                  onChange={(event) => patchDraft(key, event.target.value)}
                />
              )}
            </Field>
          ))}
        </div>
        <CheckboxField
          label={t('admin.mcp.includeDocumentHint')}
          description={t('admin.mcp.includeDocumentHintHelp')}
          checked={draft.includeDocumentHintInMcpAnswers}
          onChange={(checked) => patchDraft('includeDocumentHintInMcpAnswers', checked)}
        />
      </section>
      <section>
        <h3>{t('admin.libraries.settings.processingTitle')}</h3>
        <div className="field-grid">
          <div className="library-vision">
            <strong>{t('admin.libraries.settings.visionRequired')}</strong>
            <p>{t('admin.libraries.settings.visionHelp')}</p>
          </div>
          {required('textSearchConfig')}
        </div>
      </section>
      <section>
        <h3>{t('admin.libraries.settings.webIngestTitle')}</h3>
        <WebIngestRuleFields
          groups={['crawl', 'materialization']}
          values={values}
          error={(field) => {
            const error = errors[field]
            return showErrors && error
              ? t(`documents.patternError.${error.code}`, { line: error.line })
              : undefined
          }}
          onChange={(patch) => onChange({ draft, values: { ...values, ...patch } })}
        />
      </section>
    </form>
  )
}

export function LibraryInspector({
  row,
  saving,
  deletingId,
  onClose,
  fallbackFocus,
  onOpenDocuments,
  onBackup,
  onRestore,
  onDelete,
  onSave,
}: Readonly<LibraryInspectorProps>) {
  const { t, i18n } = useTranslation()
  const deleting = deletingId === row.id
  const queries = useLibraryInspectorQueries(row.id)
  const formId = `library-settings-${row.id}`
  const { library, retrieval } = queries
  const [edits, setEdits] = useState<SettingsFields | null>(null)
  const loading = !library.isFetchedAfterMount || !retrieval.isFetchedAfterMount
  const saved = useMemo(() => {
    if (
      loading ||
      library.isError ||
      retrieval.isError ||
      !library.data ||
      library.data.id !== row.id ||
      library.data.workspaceId !== row.workspace.id ||
      !retrieval.data
    )
      return null
    const { webIngestPolicy, ...draft } = adaptLibrarySettings(library.data, retrieval.data)
    return { draft, values: ruleText(webIngestPolicy), webIngestPolicy }
  }, [
    loading,
    library.isError,
    library.data,
    retrieval.isError,
    retrieval.data,
    row.id,
    row.workspace.id,
  ])
  const dirty =
    edits !== null &&
    (!saved || !sameFields(edits.draft, saved.draft) || !sameFields(edits.values, saved.values))
  if (edits && !dirty) setEdits(null)
  const blocked = !saved || !dirty || deleting || saving

  const { requestExit, requestClose, confirmation } = useDiscardChanges(
    dirty,
    t('admin.libraries.settings.discardConfirm', { name: row.displayName }),
    onClose,
  )

  const save = async (draft: LibrarySettingsDraft) => {
    if (blocked) return
    try {
      await onSave(row.id, draft)
      setEdits((current) => (current === edits ? null : current))
      toast.success(t('admin.libraries.settings.saveSuccess'))
    } catch {
      toast.error(t('admin.libraries.settings.saveFailed'))
    }
  }

  return (
    <Modal
      open
      onOpenChange={requestClose}
      fallbackFocus={fallbackFocus}
      dismissible={!saving}
      title={row.displayName}
      description={`${row.workspace.displayName} · ${row.slug}`}
      wide
      footer={
        <>
          <Button
            className="me-auto"
            disabled={saving || (deletingId !== null && !deleting)}
            aria-disabled={deleting}
            aria-busy={deleting}
            onClick={() => {
              if (!deleting) onDelete(row)
            }}
          >
            {deleting && <LoaderCircle className="spin" size={14} aria-hidden="true" />}
            {t(deleting ? 'admin.libraries.deleting' : 'common.delete')}
          </Button>
          <Button disabled={saving} onClick={requestClose}>
            {t(deleting ? 'common.close' : 'common.cancel')}
          </Button>
          <Button variant="default" type="submit" form={formId} disabled={blocked}>
            {saving && <LoaderCircle className="spin" size={14} />}
            {t('common.save')}
          </Button>
        </>
      }
    >
      {confirmation}
      <div className="library-inspector-grid max-md:grid-cols-1!">
        <ConnectorHealth queries={queries} locale={i18n.language} />
        <div className="snapshot-actions" inert={deleting || saving}>
          <Button onClick={() => requestExit(() => void onOpenDocuments(row))}>
            <FileText size={15} aria-hidden="true" />
            {t('nav.goToDocuments')}
          </Button>
          <LibraryBindingsLink libraryId={row.id} beforeNavigate={requestExit} />
          <Button onClick={() => onBackup(row)}>
            <Download size={14} />
            {t('admin.snapshot.export')}
          </Button>
          <Button onClick={() => onRestore(row)}>
            <Upload size={14} />
            {t('admin.snapshot.import')}
          </Button>
        </div>
      </div>
      {loading ? (
        <LoadingState />
      ) : !saved ? (
        <ErrorState
          title={t('admin.libraries.settings.loadFailed')}
          retrying={library.isFetching || retrieval.isFetching}
          onRetry={() => void Promise.all([library.refetch(), retrieval.refetch()])}
        />
      ) : (
        <SettingsForm
          formId={formId}
          fields={edits ?? saved}
          policy={saved.webIngestPolicy}
          disabled={deleting || saving}
          onChange={setEdits}
          onSave={save}
        />
      )}
    </Modal>
  )
}
