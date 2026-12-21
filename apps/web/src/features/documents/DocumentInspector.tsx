import {
  Download,
  FilePenLine,
  MoreHorizontal,
  Network,
  Pencil,
  RefreshCw,
  Trash2,
  Upload,
  X,
} from 'lucide-react'
import { useEffect, useLayoutEffect, useRef, useState, type ReactNode, type RefObject } from 'react'
import { useNavigate } from 'react-router-dom'
import { useTranslation } from 'react-i18next'
import { documentStatusLabel } from '@/shared/lib/enumLabels'

import type { DocumentHintBase, DocumentLifecycleDetail } from '@/shared/api'
import { formatBytes, formatDate, formatDocumentSize } from '@/shared/format'
import {
  ActionGroup,
  Badge,
  Button,
  ConfirmDialog,
  CopyButton,
  Drawer,
  IconButton,
  Modal,
  Progress,
  Tabs,
} from '@/shared/ui'
import type { Locale } from '@/shared/types'
import { humanizeDocumentStage } from '@/shared/lib/document-processing'

import { DocumentEditor } from './DocumentEditor'
import { DocumentHintField } from './components/documents-page/DocumentHintField'
import { useDocumentEditor, type InspectedDocument } from './components/editor/useDocumentEditor'
import {
  FactsSection,
  PipelineSection,
  RevisionsSection,
  SegmentsSection,
} from './components/documents-page/DocumentInspectorSections'
import { useDocumentInspectorController } from './components/documents-page/useDocumentInspectorController'
import { canReprocessDocument, documentProcessingNotice } from './model/documentAdapter'
import { DOCUMENT_FILE_INPUT_ACCEPT } from './model/uploadAccept'

type Section = 'pipeline' | 'revisions' | 'segments' | 'facts'

type Props = {
  activateListPollGrace: () => void
  canDelete: boolean
  canEdit: boolean
  detailPending?: boolean
  document: InspectedDocument | null
  errorMessage: (error: unknown, fallback: string) => string
  fallbackFocus: () => HTMLElement | null
  fetchSelectedDetail: (documentId: string) => Promise<void>
  lifecycle: DocumentLifecycleDetail | null
  loadFirstPage: () => Promise<void>
  locale: Locale
  onClose: () => void
}

export function DocumentInspector(props: Readonly<Props>) {
  if (!props.document) return null
  return <DocumentInspectorSession {...props} document={props.document} />
}

function DocumentInspectorSession(props: Props & { document: InspectedDocument }) {
  const closeButton = useRef<HTMLButtonElement>(null)
  const opener = useRef<HTMLElement | null>(null)
  // Changing rows resets the draft, but only closing the inspector restores focus.
  useLayoutEffect(() => {
    const active = document.activeElement
    if (active instanceof HTMLElement && active !== document.body) opener.current = active
    closeButton.current?.focus()
  }, [props.document.id])
  useEffect(
    () => () => {
      const target = opener.current
      if (target?.isConnected && document.activeElement === document.body) target.focus()
    },
    [],
  )
  return (
    <DocumentInspectorContent
      key={props.document.id}
      {...props}
      closeButton={closeButton}
      document={props.document}
    />
  )
}

function InspectorPanel({
  children,
  closeButton,
  modalOpen,
  onClose,
}: Readonly<{
  children: ReactNode
  closeButton: RefObject<HTMLButtonElement | null>
  modalOpen: boolean
  onClose: () => void
}>) {
  const { t } = useTranslation()
  const [media] = useState(() => window.matchMedia('(width < 1280px)'))
  const [narrow, setNarrow] = useState(media.matches)
  useLayoutEffect(() => {
    // Keep focus in the panel before the outgoing drawer restores the row.
    if (!narrow && document.activeElement === document.body) closeButton.current?.focus()
  }, [narrow, closeButton])
  useEffect(() => {
    // Mounting a drawer above a modal would take over its focus and Escape handler.
    if (modalOpen) return
    const resize = () => setNarrow(media.matches)
    resize()
    media.addEventListener('change', resize)
    return () => media.removeEventListener('change', resize)
  }, [media, modalOpen])
  const title = t('documents.inspector')
  if (narrow) {
    return (
      <Drawer open title={title} onOpenChange={(open) => !open && !modalOpen && onClose()}>
        {children}
      </Drawer>
    )
  }
  return (
    <aside
      className="document-inspector"
      role="dialog"
      aria-modal="false"
      aria-label={title}
      onKeyDown={(event) => {
        if (modalOpen || event.defaultPrevented || event.key !== 'Escape') return
        if (!event.currentTarget.contains(event.target as Node)) return
        event.stopPropagation()
        onClose()
      }}
    >
      <div className="dialog-heading">
        <strong>{title}</strong>
        <IconButton ref={closeButton} hint={false} label={t('common.close')} onClick={onClose}>
          <X size={18} />
        </IconButton>
      </div>
      {children}
    </aside>
  )
}

function DocumentInspectorHint({
  documentHint,
  editableHint,
  commandPending,
  onSaveHint,
}: Readonly<{
  documentHint: string | null | undefined
  editableHint: DocumentHintBase | null | undefined
  commandPending: boolean
  onSaveHint: (draft: string, base: DocumentHintBase) => Promise<string | null>
}>) {
  const { t } = useTranslation()
  const [hintEdit, setHintEdit] = useState<{ base: DocumentHintBase; draft: string } | null>(null)
  const [hintError, setHintError] = useState<string | null>(null)
  const [savingHint, setSavingHint] = useState(false)
  const restoreHintFocus = useRef(false)

  function closeHint() {
    restoreHintFocus.current = true
    setHintEdit(null)
    setHintError(null)
  }

  function focusEditHint(button: HTMLButtonElement | null) {
    if (!button || !restoreHintFocus.current) return
    restoreHintFocus.current = false
    const { activeElement, body } = button.ownerDocument
    if (activeElement === body) button.focus()
  }

  async function saveHint() {
    if (!hintEdit || savingHint || !editableHint) return
    setSavingHint(true)
    setHintError(null)
    const error = await onSaveHint(hintEdit.draft, hintEdit.base)
    setSavingHint(false)
    if (error === null) closeHint()
    else setHintError(error)
  }

  return (
    <div className="inspector-hint">
      {hintEdit ? (
        <>
          <DocumentHintField
            value={hintEdit.draft}
            onChange={(draft) => setHintEdit({ ...hintEdit, draft })}
            error={hintError}
            disabled={savingHint}
            autoFocus
          />
          <ActionGroup align="end">
            <Button size="sm" disabled={savingHint} onClick={closeHint}>
              {t('common.cancel')}
            </Button>
            <Button
              size="sm"
              variant="default"
              disabled={savingHint || !editableHint || commandPending}
              onClick={() => void saveHint()}
            >
              {t('common.save')}
            </Button>
          </ActionGroup>
        </>
      ) : (
        <>
          <div className="inspector-hint__label">
            <span>{t('documents.documentHint')}</span>
            {editableHint && (
              <IconButton
                ref={focusEditHint}
                label={t('documents.documentHintEditAria')}
                onClick={() => {
                  setHintError(null)
                  setHintEdit({ base: editableHint, draft: editableHint.documentHint ?? '' })
                }}
              >
                <Pencil size={13} />
              </IconButton>
            )}
          </div>
          {documentHint && <p>{documentHint}</p>}
        </>
      )}
    </div>
  )
}

function DocumentInspectorActions({
  canDelete,
  canEdit,
  commandPending,
  detailPending,
  document,
  downloadError,
  editorEnabled,
  graphReady,
  onDelete,
  onDownload,
  onOpenEditor,
  onOpenGraph,
  onOpenReplace,
  onRetry,
  replaceAvailable,
  reprocessAvailable,
  reprocessLabel,
  savingHint,
}: Readonly<{
  canDelete: boolean
  canEdit: boolean
  commandPending: boolean
  detailPending: boolean | undefined
  document: InspectedDocument
  downloadError: string | undefined
  editorEnabled: boolean
  graphReady: boolean
  onDelete: () => void
  onDownload: () => void
  onOpenEditor: () => void
  onOpenGraph: () => void
  onOpenReplace: () => void
  onRetry: () => void
  replaceAvailable: boolean
  reprocessAvailable: boolean
  reprocessLabel: string
  savingHint: boolean
}>) {
  const { t } = useTranslation()
  return (
    <div className="inspector-actions">
      {replaceAvailable && (
        <Button
          size="sm"
          variant={document.status === 'failed' ? 'default' : 'outline'}
          disabled={commandPending}
          onClick={onOpenReplace}
        >
          <Upload size={14} />
          {t('documents.replaceFile')}
        </Button>
      )}
      {canEdit && reprocessAvailable && (
        <Button
          size="sm"
          aria-disabled={commandPending}
          onClick={commandPending ? undefined : onRetry}
        >
          <RefreshCw size={14} />
          {reprocessLabel}
        </Button>
      )}
      {replaceAvailable && (
        <Button
          size="sm"
          disabled={!editorEnabled || detailPending || savingHint || commandPending}
          onClick={onOpenEditor}
        >
          <FilePenLine size={14} />
          {document.editorSource ? t('common.edit') : t('documents.viewDocument')}
        </Button>
      )}
      <div>
        <Button
          size="sm"
          aria-describedby={downloadError ? 'document-download-error' : undefined}
          onClick={onDownload}
        >
          <Download size={14} />
          {t('documents.downloadDocument')}
        </Button>
        {downloadError && (
          <p id="document-download-error" className="pui-field__error" role="alert">
            {downloadError}
          </p>
        )}
      </div>
      {(graphReady || canDelete) && (
        <details className="inspector-more">
          <IconButton
            asChild
            size="icon-sm"
            variant="outline"
            label={t('documents.moreActions')}
          >
            <summary>
              <MoreHorizontal aria-hidden="true" />
            </summary>
          </IconButton>
          <div>
            {graphReady && (
              <Button size="sm" variant="ghost" onClick={onOpenGraph}>
                <Network size={14} />
                {t('documents.viewInGraph')}
              </Button>
            )}
            {canDelete && (
              <Button
                size="sm"
                variant="destructive"
                disabled={commandPending}
                onClick={onDelete}
              >
                <Trash2 size={14} />
                {t('documents.delete')}
              </Button>
            )}
          </div>
        </details>
      )}
    </div>
  )
}

function DocumentFailureCard({
  canEdit,
  documentStatus,
  failure,
  reprocessAvailable,
  reprocessLabel,
}: Readonly<{
  canEdit: boolean
  documentStatus: InspectedDocument['status']
  failure: NonNullable<ReturnType<typeof documentProcessingNotice>>
  reprocessAvailable: boolean
  reprocessLabel: string
}>) {
  const { t } = useTranslation()
  const actionText =
    canEdit && reprocessAvailable && documentStatus === 'ready'
      ? t('documents.graphRefreshReprocess', { action: reprocessLabel })
      : failure.action
  return (
    <div className="failure-card" data-tone={documentStatus === 'ready' ? 'warning' : 'failed'}>
      <strong>{failure.title}</strong>
      <p>{failure.summary}</p>
      <dl>
        <div>
          <dt>{t('documents.impact')}</dt>
          <dd>{failure.impact}</dd>
        </div>
        <div>
          <dt>{t('documents.failureActionLabel')}</dt>
          <dd>{actionText}</dd>
        </div>
      </dl>
      {failure.diagnosticCode && (
        <CopyButton value={failure.diagnosticCode} label={failure.diagnosticCode} />
      )}
    </div>
  )
}

function DocumentReplaceModal({
  commandPending,
  fileName,
  onClose,
  onReplace,
  onSelectFile,
  open,
  replaceError,
  replacement,
}: Readonly<{
  commandPending: boolean
  fileName: string | null | undefined
  onClose: () => void
  onReplace: () => void
  onSelectFile: (file: File) => void
  open: boolean
  replaceError: string | undefined
  replacement: { file: File; key: string } | null
}>) {
  const { t } = useTranslation()
  const replaceInput = useRef<HTMLInputElement>(null)
  return (
    <Modal
      open={open}
      onOpenChange={onClose}
      dismissible={!commandPending}
      title={t('documents.replaceFileTitle')}
      description={t('documents.replaceFileDesc', {
        name: fileName ?? t('common.notAvailable'),
      })}
      footer={
        <>
          <Button disabled={commandPending} onClick={onClose}>
            {t('common.cancel')}
          </Button>
          <Button
            variant="default"
            disabled={!replacement}
            aria-describedby={replaceError ? 'document-replace-error' : undefined}
            aria-disabled={commandPending}
            aria-busy={commandPending}
            onClick={onReplace}
          >
            {t('documents.replace')}
          </Button>
        </>
      }
    >
      {replaceError && (
        <p id="document-replace-error" className="pui-field__error" role="alert">
          {replaceError}
        </p>
      )}
      <button
        type="button"
        className="replace-dropzone"
        disabled={commandPending}
        onClick={() => replaceInput.current?.click()}
      >
        <Upload size={24} />
        <strong>{replacement?.file.name ?? t('documents.selectFile')}</strong>
        <span>
          {replacement ? formatBytes(replacement.file.size) : t('documents.selectFileHint')}
        </span>
      </button>
      <input
        ref={replaceInput}
        className="visually-hidden"
        type="file"
        disabled={commandPending}
        accept={DOCUMENT_FILE_INPUT_ACCEPT}
        onChange={(event) => {
          const file = event.target.files?.[0]
          if (file) onSelectFile(file)
        }}
      />
    </Modal>
  )
}

function DocumentInspectorContent(
  props: Props & { closeButton: RefObject<HTMLButtonElement | null>; document: InspectedDocument },
) {
  const { t } = useTranslation()
  const navigate = useNavigate()
  const { closeButton } = props
  const [section, setSection] = useState<Section>('pipeline')
  const [savingHint, setSavingHint] = useState(false)
  const [deleteKey, setDeleteKey] = useState<string | null>(null)
  const [replaceOpen, setReplaceOpen] = useState(false)
  const [replacement, setReplacement] = useState<{ file: File; key: string } | null>(null)
  const inspector = useDocumentInspectorController({
    activateListPollGrace: props.activateListPollGrace,
    document: props.document,
    errorMessage: props.errorMessage,
    fetchSelectedDetail: props.fetchSelectedDetail,
    loadFirstPage: props.loadFirstPage,
    onClose: props.onClose,
    section,
    t,
  })
  const document = props.document
  const { commandPending } = inspector
  const editableHint = props.canEdit ? document.hintBase : null
  function closeReplacement() {
    if (inspector.isCommandPending()) return
    setReplaceOpen(false)
    setReplacement(null)
  }
  async function replace() {
    if (!replacement || commandPending) return
    if (await inspector.replace(replacement.file, replacement.key)) closeReplacement()
  }
  async function handleSaveHint(draft: string, base: DocumentHintBase) {
    setSavingHint(true)
    const error = await inspector.saveHint(draft, base)
    setSavingHint(false)
    return error
  }
  const editor = useDocumentEditor({
    document,
    canEdit: props.canEdit,
    fetchSelectedDetail: props.fetchSelectedDetail,
    onDocumentSaved: inspector.refreshAfterReplacement,
  })
  const { session } = editor
  const failure = document.failureNotice ?? documentProcessingNotice(document, t)
  const graphReady =
    !failure && ['readable', 'graph_sparse', 'graph_ready'].includes(document.readiness)
  const replaceAvailable = props.canEdit && document.documentState === 'active'
  // `ready` is reprocessed to rebuild a missing index, not to retry a failed
  // attempt, so the control is named for what it does and is not gated by the
  // server's failed-attempt `canRetry` flag.
  const reprocessAvailable = canReprocessDocument(document)
  const reprocessLabel =
    document.status === 'ready' ? t('documents.reprocess') : t('documents.retryProcessing')
  const stage = humanizeDocumentStage(document.stage, t)
  const progressLabel = stage ?? t('documents.pipeline')

  return (
    <>
      <InspectorPanel
        closeButton={closeButton}
        modalOpen={deleteKey !== null || replaceOpen || session !== null}
        onClose={props.onClose}
      >
        <div className="inspector">
          <div className="inspector-title">
            <div>
              <h2>
                {document.fileName ??
                  (props.detailPending ? t('common.loading') : t('common.notAvailable'))}
              </h2>
            </div>
            <Badge tone={document.status}>{documentStatusLabel(document.status, t)}</Badge>
          </div>
          {document.status === 'processing' && (
            <div className="inspector-progress">
              <span>
                {stage && `${stage} · `}
                {document.progressPercent ?? 0}%
              </span>
              <Progress value={document.progressPercent ?? 0} label={progressLabel} />
            </div>
          )}
          <DocumentInspectorActions
            canDelete={props.canDelete}
            canEdit={props.canEdit}
            commandPending={commandPending}
            detailPending={props.detailPending}
            document={document}
            downloadError={inspector.operationErrors?.['download:']}
            editorEnabled={editor.enabled}
            graphReady={graphReady}
            onDelete={() => setDeleteKey(crypto.randomUUID())}
            onDownload={() => void inspector.download()}
            onOpenEditor={() => void editor.openEditor()}
            onOpenGraph={() => navigate(`/graph?nodeId=${encodeURIComponent(document.id)}`)}
            onOpenReplace={() => setReplaceOpen(true)}
            onRetry={inspector.retry}
            replaceAvailable={replaceAvailable}
            reprocessAvailable={reprocessAvailable}
            reprocessLabel={reprocessLabel}
            savingHint={savingHint}
          />
          {props.canEdit && (document.status === 'processing' || document.status === 'queued') && (
            <small>{t('documents.editUnavailableProcessing')}</small>
          )}
          {failure && (
            <DocumentFailureCard
              canEdit={props.canEdit}
              documentStatus={document.status}
              failure={failure}
              reprocessAvailable={reprocessAvailable}
              reprocessLabel={reprocessLabel}
            />
          )}
          <dl className="inspector-facts">
            <div>
              <dt>{t('documents.type')}</dt>
              <dd>{document.fileType ?? '—'}</dd>
            </div>
            <div>
              <dt>{t('documents.size')}</dt>
              <dd>{formatDocumentSize(document.fileSize)}</dd>
            </div>
            <div>
              <dt>{t('documents.uploaded')}</dt>
              <dd>{formatDate(document.uploadedAt, props.locale, { dateStyle: 'medium' })}</dd>
            </div>
          </dl>
          <details className="inspector-technical">
            <summary>{t('documents.technicalData')}</summary>
            <dl>
              <div>
                <dt>{t('documents.externalKey')}</dt>
                <dd className="copy-row">
                  <code>{document.externalKey ?? '—'}</code>
                  {document.externalKey && <CopyButton value={document.externalKey} />}
                </dd>
              </div>
              <div>
                <dt>{t('documents.documentId')}</dt>
                <dd className="copy-row">
                  <code>{document.id}</code>
                  <CopyButton value={document.id} />
                </dd>
              </div>
            </dl>
          </details>
          <DocumentInspectorHint
            documentHint={document.documentHint}
            editableHint={editableHint}
            commandPending={commandPending}
            onSaveHint={handleSaveHint}
          />
          <Tabs
            id="document-inspector-sections"
            value={section}
            onChange={(value) => setSection(value)}
            label={t('common.details')}
            items={[
              { value: 'pipeline', label: t('documents.pipeline') },
              { value: 'revisions', label: t('documents.revisions') },
              { value: 'segments', label: t('documents.segments') },
              { value: 'facts', label: t('documents.facts') },
            ]}
          >
            {section === 'pipeline' && (
              <PipelineSection lifecycle={props.lifecycle} locale={props.locale} />
            )}
            {section === 'revisions' && (
              <RevisionsSection controller={inspector} locale={props.locale} />
            )}
            {section === 'segments' && <SegmentsSection controller={inspector} />}
            {section === 'facts' && <FactsSection controller={inspector} />}
          </Tabs>
        </div>
      </InspectorPanel>
      {deleteKey && (
        <ConfirmDialog
          label={t('documents.deleteDoc')}
          action={t('documents.delete')}
          description={t('documents.confirmDelete', {
            name: document.fileName ?? t('common.notAvailable'),
          })}
          pending={commandPending}
          error={inspector.operationErrors?.remove || undefined}
          fallbackFocus={props.fallbackFocus}
          onClose={() => {
            if (!inspector.isCommandPending()) setDeleteKey(null)
          }}
          onConfirm={() => void inspector.remove(deleteKey)}
        />
      )}
      <DocumentReplaceModal
        commandPending={commandPending}
        fileName={document.fileName}
        onClose={closeReplacement}
        onReplace={() => void replace()}
        onSelectFile={(file) => setReplacement({ file, key: crypto.randomUUID() })}
        open={replaceOpen}
        replaceError={inspector.operationErrors?.replace}
        replacement={replacement}
      />
      {session && (
        <DocumentEditor
          document={session.document}
          error={session.error}
          markdown={session.original}
          onClose={editor.closeEditor}
          onRetry={editor.openEditor}
          onSave={editor.saveEditor}
          readOnly={!session.document.editorSource || !editor.enabled}
          saving={session.saving}
        />
      )}
    </>
  )
}
