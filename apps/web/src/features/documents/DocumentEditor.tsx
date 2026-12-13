import { Bold, Code2, Italic, List, Save, WrapText } from 'lucide-react'
import { useEffect, useId, useMemo, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'

import type { DocumentItem } from '@/shared/types'
import { useDiscardChanges } from '@/shared/hooks/useDiscardChanges'
import { Badge, Button, Modal } from '@/shared/ui'
import {
  resolveEditorSurfaceMode,
  type EditorSurfaceMode,
} from './components/editor/editorSurfaceMode'
import { formatDocumentTypeLabel, getDocumentSourceFormat } from './model/documentAdapter'

const EDITOR_SURFACE_LABEL_KEYS: Readonly<Record<EditorSurfaceMode, string>> = {
  code: 'documents.editor.codeMode',
  prose: 'documents.editor.proseMode',
  raw_text: 'documents.editor.proseMode',
  table: 'documents.editor.tableMode',
}

type Props = {
  document: DocumentItem
  error: string | null
  markdown: string | null
  onClose: () => void
  onRetry: () => Promise<void>
  onSave: (markdown: string) => Promise<void>
  readOnly: boolean
  saving: boolean
}

function editorStatus(readOnly: boolean, dirty: boolean): 'readOnly' | 'unsaved' | 'synced' {
  if (readOnly) return 'readOnly'
  return dirty ? 'unsaved' : 'synced'
}

export function DocumentEditor({
  document,
  error,
  markdown,
  onClose,
  onRetry,
  onSave,
  readOnly,
  saving,
}: Readonly<Props>) {
  const { t } = useTranslation()
  const baseline = useMemo(
    () => markdown?.replace(/^\uFEFF/, '').replace(/\r\n?/g, '\n') ?? '',
    [markdown],
  )
  const [edits, setDraft] = useState<string | null>(null)
  const draft = edits ?? baseline
  const [wrap, setWrap] = useState(true)
  const textareaRef = useRef<HTMLTextAreaElement>(null)
  const alertRef = useRef<HTMLDivElement>(null)
  const errorId = useId()
  useEffect(() => {
    if (markdown !== null) textareaRef.current?.focus()
  }, [markdown])
  useEffect(() => {
    if (error) alertRef.current?.focus()
  }, [error])
  const dirty = draft !== baseline
  const sourceFormat = getDocumentSourceFormat(document)
  const documentTypeLabel = formatDocumentTypeLabel(document.fileType, document.sourceKind, t, {
    sourceUri: document.sourceUri,
    fileName: document.fileName ?? undefined,
  })
  const surface = useMemo(
    () => resolveEditorSurfaceMode({ markdown: baseline, sourceFormat }),
    [sourceFormat, baseline],
  )
  const { requestClose, confirmation } = useDiscardChanges(
    dirty,
    t('documents.editor.unsavedConfirm'),
    onClose,
  )
  const surround = (prefix: string, suffix = prefix) => {
    const textarea = textareaRef.current
    if (!textarea) return
    const start = textarea.selectionStart
    const end = textarea.selectionEnd
    setDraft(
      `${draft.slice(0, start)}${prefix}${draft.slice(start, end)}${suffix}${draft.slice(end)}`,
    )
    requestAnimationFrame(() => textarea.focus())
  }
  const status = {
    readOnly: t('documents.editor.readOnly'),
    unsaved: t('common.unsaved'),
    synced: t('documents.editor.synced'),
  }[editorStatus(readOnly, dirty)]
  return (
    <Modal
      open
      onOpenChange={requestClose}
      dismissible={!saving}
      wide
      title={readOnly ? t('documents.editor.viewerTitle') : t('documents.editor.title')}
      description={document.fileName ?? undefined}
      footer={
        markdown !== null && (
          <>
            <span className={`save-state ${dirty ? '' : 'is-saved'}`}>{status}</span>
            {!readOnly && (
              <Button
                variant="default"
                disabled={!dirty || saving}
                onClick={() => void onSave(draft)}
              >
                <Save size={15} />
                {saving ? t('documents.editor.saving') : t('documents.editor.save')}
              </Button>
            )}
          </>
        )
      }
    >
      {confirmation}
      {markdown === null && !error && (
        <div className="state-card" role="status">
          {t('documents.editor.loading')}
        </div>
      )}
      {markdown === null && error && (
        <div className="state-card" role="alert" ref={alertRef} tabIndex={-1}>
          <strong>{error}</strong>
          <Button onClick={() => void onRetry()}>{t('common.tryAgain')}</Button>
        </div>
      )}
      {markdown !== null && (
        <div className="editor-shell">
          <div className="editor-meta">
            <Badge>{t(EDITOR_SURFACE_LABEL_KEYS[surface])}</Badge>
            <span>{documentTypeLabel}</span>
          </div>
          {!readOnly && surface === 'prose' && (
            <fieldset className="editor-toolbar" disabled={saving}>
              <Button
                size="icon"
                variant="ghost"
                aria-label={t('documents.editor.bold')}
                onClick={() => surround('**')}
              >
                <Bold size={15} />
              </Button>
              <Button
                size="icon"
                variant="ghost"
                aria-label={t('documents.editor.italic')}
                onClick={() => surround('_')}
              >
                <Italic size={15} />
              </Button>
              <Button
                size="icon"
                variant="ghost"
                aria-label={t('documents.editor.bullets')}
                onClick={() => surround('- ', '')}
              >
                <List size={15} />
              </Button>
              <Button
                size="icon"
                variant="ghost"
                aria-label={t('documents.editor.code')}
                onClick={() => surround('`', '`')}
              >
                <Code2 size={15} />
              </Button>
              <Button
                size="icon"
                variant="ghost"
                aria-label={t('documents.editor.lineWrap')}
                aria-pressed={wrap}
                onClick={() => setWrap((value) => !value)}
              >
                <WrapText size={15} />
              </Button>
            </fieldset>
          )}
          <textarea
            ref={textareaRef}
            className={`document-editor-surface document-editor-surface--${surface} ${wrap ? 'is-wrapped' : ''}`}
            value={draft}
            onChange={(event) => setDraft(event.target.value)}
            readOnly={readOnly}
            disabled={saving}
            spellCheck={surface === 'prose'}
            aria-label={document.fileName ?? t('common.notAvailable')}
            aria-describedby={error ? errorId : undefined}
          />
          {error && (
            <div className="inline-alert" role="alert" id={errorId} ref={alertRef} tabIndex={-1}>
              {error}
            </div>
          )}
        </div>
      )}
    </Modal>
  )
}
