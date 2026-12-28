import {
  ChevronLeft,
  ChevronRight,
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
import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  type ReactNode,
  type RefObject,
} from 'react'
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
import type {
  DocumentNavigation,
  DocumentNavigationDirection,
  DocumentNeighbor,
} from './components/documents-page/useDocumentsQueries'
import { canReprocessDocument, documentProcessingNotice } from './model/documentAdapter'
import { DOCUMENT_FILE_INPUT_ACCEPT } from './model/uploadAccept'

type Section = 'pipeline' | 'revisions' | 'segments' | 'facts'

export type DocumentSelectionGuard = (proceed: () => void) => void

type Props = {
  activateListPollGrace: () => void
  canDelete: boolean
  canEdit: boolean
  detailPending?: boolean
  document: InspectedDocument | null
  errorMessage: (error: unknown, fallback: string) => string
  fallbackFocus: () => HTMLElement | null
  fetchSelectedDetail: (documentId: string) => Promise<void>
  focusDocumentRow?: (documentId: string) => boolean
  lifecycle: DocumentLifecycleDetail | null
  loadFirstPage: () => Promise<void>
  locale: Locale
  navigation: DocumentNavigation
  onClose: () => void
  registerSelectionGuard?: (guard: DocumentSelectionGuard | null) => void
}

type PendingInspectorAction =
  | { kind: 'close' }
  | { kind: 'navigate'; direction: DocumentNavigationDirection }
  | { kind: 'select'; proceed: () => void }

type ResolvedInspectorProps = Omit<Props, 'document'> & {
  document: InspectedDocument
}

type InspectorContentProps = ResolvedInspectorProps & {
  closeButton: RefObject<HTMLButtonElement | null>
  externalModalOpen: boolean
  hintResetVersion: number
  nextButton: RefObject<HTMLButtonElement | null>
  onCloseAfterCommand: (documentId: string) => void
  onHintDirtyChange: (documentId: string, dirty: boolean) => void
  onNavigate: (direction: DocumentNavigationDirection) => void
  onSectionChange: (section: Section) => void
  previousButton: RefObject<HTMLButtonElement | null>
  section: Section
}

export function DocumentInspector(props: Readonly<Props>) {
  if (!props.document) return null
  return <DocumentInspectorSession {...props} document={props.document} />
}

function DocumentInspectorSession(props: ResolvedInspectorProps) {
  const { t } = useTranslation()
  const closeButton = useRef<HTMLButtonElement>(null)
  const previousButton = useRef<HTMLButtonElement>(null)
  const nextButton = useRef<HTMLButtonElement>(null)
  const opener = useRef<HTMLElement | null>(null)
  const focusDirection = useRef<DocumentNavigationDirection | null>(null)
  const hintDirtyRef = useRef(false)
  const latestProps = useRef(props)
  const latestDocumentId = useRef(props.document.id)
  useLayoutEffect(() => {
    latestProps.current = props
    latestDocumentId.current = props.document.id
  })
  const [section, setSection] = useState<Section>('pipeline')
  const [hintDirtyState, setHintDirtyState] = useState({
    documentId: props.document.id,
    dirty: false,
  })
  const [hintResetVersion, setHintResetVersion] = useState(0)
  const [pendingAction, setPendingAction] = useState<PendingInspectorAction | null>(null)
  const hintDirty = hintDirtyState.documentId === props.document.id && hintDirtyState.dirty

  const restoreFocus = useCallback((documentId: string) => {
    const latest = latestProps.current
    if (latest.focusDocumentRow) {
      if (latest.focusDocumentRow(documentId)) return
      const fallback = latest.fallbackFocus()
      if (fallback?.isConnected) fallback.focus()
      return
    }
    const fallback = latest.fallbackFocus()
    if (fallback?.isConnected) {
      fallback.focus()
      return
    }
    if (opener.current?.isConnected) opener.current.focus()
  }, [])

  const closeImmediately = useCallback(
    (expectedDocumentId: string) => {
      if (expectedDocumentId !== latestDocumentId.current) return
      restoreFocus(expectedDocumentId)
      latestProps.current.onClose()
    },
    [restoreFocus],
  )

  const discardDraft = useCallback(() => {
    hintDirtyRef.current = false
    setHintResetVersion((value) => value + 1)
    setHintDirtyState({ documentId: latestDocumentId.current, dirty: false })
  }, [])

  const executeNavigation = useCallback(
    (direction: DocumentNavigationDirection) => {
      const latest = latestProps.current
      const neighbor =
        direction === 'previous' ? latest.navigation.previous : latest.navigation.next
      if (
        latest.navigation.pending ||
        (neighbor.status !== 'available' && neighbor.status !== 'error')
      ) {
        return
      }
      focusDirection.current = direction
      discardDraft()
      if (direction === 'previous') latest.navigation.goToPrevious()
      else latest.navigation.goToNext()
    },
    [discardDraft],
  )

  const requestNavigate = useCallback(
    (direction: DocumentNavigationDirection) => {
      if (hintDirty) {
        setPendingAction({ kind: 'navigate', direction })
        return
      }
      executeNavigation(direction)
    },
    [executeNavigation, hintDirty],
  )

  const selectionGuard = useCallback<DocumentSelectionGuard>(
    (proceed) => {
      if (hintDirty) {
        setPendingAction({ kind: 'select', proceed })
        return
      }
      proceed()
    },
    [hintDirty],
  )

  useEffect(() => {
    latestProps.current.registerSelectionGuard?.(selectionGuard)
    return () => {
      latestProps.current.registerSelectionGuard?.(null)
    }
  }, [selectionGuard])

  const requestClose = useCallback(() => {
    if (hintDirty) {
      setPendingAction({ kind: 'close' })
      return
    }
    closeImmediately(latestDocumentId.current)
  }, [closeImmediately, hintDirty])

  const reportHintDirty = useCallback((documentId: string, dirty: boolean) => {
    const wasDirty = hintDirtyRef.current
    hintDirtyRef.current = dirty
    setHintDirtyState((current) =>
      current.documentId === documentId && current.dirty === dirty
        ? current
        : { documentId, dirty },
    )
    if (dirty && !wasDirty && latestProps.current.navigation.pending) {
      latestProps.current.navigation.cancelPending()
    }
  }, [])

  // Changing rows resets the document draft, but only closing the inspector
  // restores focus; navigation keeps focus on the same transition control.
  useLayoutEffect(() => {
    hintDirtyRef.current = false
    const active = document.activeElement
    const external =
      active instanceof HTMLElement &&
      active !== document.body &&
      !active.closest('[role="dialog"]')
    if (external) {
      opener.current = active
      focusDirection.current = null
    }
    const direction = focusDirection.current
    focusDirection.current = null
    if (direction) {
      const button = direction === 'previous' ? previousButton.current : nextButton.current
      if (button?.isConnected) {
        button.focus()
        return
      }
    }
    closeButton.current?.focus()
  }, [props.document.id])

  useEffect(
    () => () => {
      const active = document.activeElement
      if (active && active !== document.body) return
      restoreFocus(latestDocumentId.current)
    },
    [restoreFocus],
  )

  return (
    <>
      <DocumentInspectorContent
        key={props.document.id}
        {...props}
        closeButton={closeButton}
        document={props.document}
        externalModalOpen={pendingAction !== null}
        hintResetVersion={hintResetVersion}
        nextButton={nextButton}
        onClose={requestClose}
        onCloseAfterCommand={closeImmediately}
        onHintDirtyChange={reportHintDirty}
        onNavigate={requestNavigate}
        onSectionChange={setSection}
        previousButton={previousButton}
        section={section}
      />
      {pendingAction && (
        <ConfirmDialog
          label={t('common.unsaved')}
          action={t('common.discard')}
          description={t('documents.editor.unsavedConfirm')}
          fallbackFocus={() => previousButton.current ?? nextButton.current ?? closeButton.current}
          onClose={() => setPendingAction(null)}
          onConfirm={() => {
            const action = pendingAction
            setPendingAction(null)
            if (action.kind === 'close') closeImmediately(latestDocumentId.current)
            else if (action.kind === 'navigate') executeNavigation(action.direction)
            else {
              discardDraft()
              action.proceed()
            }
          }}
        />
      )}
    </>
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

function neighborLabel(
  direction: DocumentNavigationDirection,
  state: DocumentNeighbor,
  t: ReturnType<typeof useTranslation>['t'],
): string {
  const keys =
    direction === 'previous'
      ? {
          named: 'documents.inspectorPreviousNamed',
          available: 'documents.inspectorPrevious',
          unavailable: 'documents.inspectorPreviousUnavailable',
          loading: 'documents.inspectorPreviousLoading',
          error: 'documents.inspectorPreviousRetry',
        }
      : {
          named: 'documents.inspectorNextNamed',
          available: 'documents.inspectorNext',
          unavailable: 'documents.inspectorNextUnavailable',
          loading: 'documents.inspectorNextLoading',
          error: 'documents.inspectorNextRetry',
        }
  switch (state.status) {
    case 'available':
      return state.document?.fileName
        ? t(keys.named, { name: state.document.fileName })
        : t(keys.available)
    case 'loading':
      return t(keys.loading)
    case 'error':
      return t(keys.error)
    case 'unavailable':
      return t(keys.unavailable)
  }
}

function DocumentInspectorNavigation({
  busy,
  navigation,
  nextButton,
  onNavigate,
  previousButton,
}: Readonly<{
  busy: boolean
  navigation: DocumentNavigation
  nextButton: RefObject<HTMLButtonElement | null>
  onNavigate: (direction: DocumentNavigationDirection) => void
  previousButton: RefObject<HTMLButtonElement | null>
}>) {
  const { t } = useTranslation()
  const previousDisabled =
    busy || (navigation.previous.status !== 'available' && navigation.previous.status !== 'error')
  const nextDisabled =
    busy || (navigation.next.status !== 'available' && navigation.next.status !== 'error')
  return (
    <div
      className="inspector-document-navigation"
      role="group"
      aria-label={t('documents.inspectorNavigation')}
    >
      <Button
        ref={previousButton}
        data-inspector-nav="previous"
        size="sm"
        variant="outline"
        aria-label={neighborLabel('previous', navigation.previous, t)}
        aria-disabled={previousDisabled || undefined}
        aria-busy={navigation.previous.status === 'loading' || undefined}
        onClick={previousDisabled ? undefined : () => onNavigate('previous')}
      >
        <ChevronLeft size={16} aria-hidden="true" />
        {t('documents.previous')}
      </Button>
      <Button
        ref={nextButton}
        data-inspector-nav="next"
        size="sm"
        variant="outline"
        aria-label={neighborLabel('next', navigation.next, t)}
        aria-disabled={nextDisabled || undefined}
        aria-busy={navigation.next.status === 'loading' || undefined}
        onClick={nextDisabled ? undefined : () => onNavigate('next')}
      >
        {t('documents.next')}
        <ChevronRight size={16} aria-hidden="true" />
      </Button>
      {navigation.error && (
        <p className="pui-field__error inspector-document-navigation__error" role="alert">
          {navigation.error}
        </p>
      )}
    </div>
  )
}

function DocumentInspectorHint({
  documentHint,
  editableHint,
  commandPending,
  onDirtyChange,
  onSaveHint,
  transitionPending,
}: Readonly<{
  documentHint: string | null | undefined
  editableHint: DocumentHintBase | null | undefined
  commandPending: boolean
  onDirtyChange: (dirty: boolean) => void
  onSaveHint: (draft: string, base: DocumentHintBase) => Promise<string | null>
  transitionPending: boolean
}>) {
  const { t } = useTranslation()
  const [hintEdit, setHintEdit] = useState<{ base: DocumentHintBase; draft: string } | null>(null)
  const [hintError, setHintError] = useState<string | null>(null)
  const [savingHint, setSavingHint] = useState(false)
  const restoreHintFocus = useRef(false)
  const dirty = hintEdit !== null && hintEdit.draft !== (hintEdit.base.documentHint ?? '')

  // Only a mounted editor can change the guard, even if an old save finishes later.
  useLayoutEffect(() => {
    onDirtyChange(dirty)
  }, [dirty, onDirtyChange])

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
    if (!hintEdit || savingHint || !editableHint || transitionPending) return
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
              disabled={savingHint || !editableHint || commandPending || transitionPending}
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
                disabled={transitionPending}
                onClick={() => {
                  if (transitionPending) return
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
  transitionPending,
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
  transitionPending: boolean
}>) {
  const { t } = useTranslation()
  return (
    <div className="inspector-actions">
      {replaceAvailable && (
        <Button
          size="sm"
          variant={document.status === 'failed' ? 'default' : 'outline'}
          disabled={commandPending || transitionPending}
          onClick={onOpenReplace}
        >
          <Upload size={14} />
          {t('documents.replaceFile')}
        </Button>
      )}
      {canEdit && reprocessAvailable && (
        <Button
          size="sm"
          aria-disabled={commandPending || transitionPending}
          onClick={commandPending || transitionPending ? undefined : onRetry}
        >
          <RefreshCw size={14} />
          {reprocessLabel}
        </Button>
      )}
      {replaceAvailable && (
        <Button
          size="sm"
          disabled={
            !editorEnabled || detailPending || savingHint || commandPending || transitionPending
          }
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
          <IconButton asChild size="icon-sm" variant="outline" label={t('documents.moreActions')}>
            <summary>
              <MoreHorizontal aria-hidden="true" />
            </summary>
          </IconButton>
          <div>
            {graphReady && (
              <Button size="sm" variant="ghost" disabled={transitionPending} onClick={onOpenGraph}>
                <Network size={14} />
                {t('documents.viewInGraph')}
              </Button>
            )}
            {canDelete && (
              <Button
                size="sm"
                variant="destructive"
                disabled={commandPending || transitionPending}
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

function DocumentInspectorContent(props: InspectorContentProps) {
  const { t } = useTranslation()
  const navigate = useNavigate()
  const { closeButton, document, onHintDirtyChange, section } = props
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
    onClose: () => props.onCloseAfterCommand(document.id),
    section,
    t,
  })
  const { commandPending } = inspector
  const reportHintDirty = useCallback(
    (dirty: boolean) => onHintDirtyChange(document.id, dirty),
    [document.id, onHintDirtyChange],
  )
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
  const transitionPending = props.navigation.pending !== null
  const navigationBusy =
    transitionPending ||
    savingHint ||
    commandPending ||
    deleteKey !== null ||
    replaceOpen ||
    session !== null ||
    props.externalModalOpen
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
        modalOpen={deleteKey !== null || replaceOpen || session !== null || props.externalModalOpen}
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
          <DocumentInspectorNavigation
            busy={navigationBusy}
            navigation={props.navigation}
            nextButton={props.nextButton}
            onNavigate={props.onNavigate}
            previousButton={props.previousButton}
          />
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
            onDelete={() => {
              if (!transitionPending) setDeleteKey(crypto.randomUUID())
            }}
            onDownload={() => void inspector.download()}
            onOpenEditor={() => {
              if (!transitionPending) void editor.openEditor()
            }}
            onOpenGraph={() => {
              if (!transitionPending) {
                void navigate(`/graph?nodeId=${encodeURIComponent(document.id)}`)
              }
            }}
            onOpenReplace={() => {
              if (!transitionPending) setReplaceOpen(true)
            }}
            onRetry={inspector.retry}
            replaceAvailable={replaceAvailable}
            reprocessAvailable={reprocessAvailable}
            reprocessLabel={reprocessLabel}
            savingHint={savingHint}
            transitionPending={transitionPending}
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
            key={props.hintResetVersion}
            documentHint={document.documentHint}
            editableHint={editableHint}
            commandPending={commandPending}
            onDirtyChange={reportHintDirty}
            onSaveHint={handleSaveHint}
            transitionPending={transitionPending}
          />
          <Tabs
            id="document-inspector-sections"
            value={section}
            onChange={(value) => props.onSectionChange(value)}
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
