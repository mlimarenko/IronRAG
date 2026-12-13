import { useState } from 'react'
import { useTranslation } from 'react-i18next'
import { toast } from 'sonner'

import { type DocumentHintBase, documentsApi } from '@/shared/api'
import type { DocumentItem } from '@/shared/types'
import { documentEditConflict } from '../documents-page/documentsPageState'
import type { editableSource } from './editorSurfaceMode'

export type InspectedDocument = DocumentItem & {
  documentHint?: string | undefined
  hintBase?: DocumentHintBase | null
  editorSource?: ReturnType<typeof editableSource>
}

type Session = {
  document: InspectedDocument
  original: string | null
  error: string | null
  saving: boolean
}

type Options = {
  document: InspectedDocument
  canEdit: boolean
  fetchSelectedDetail: (documentId: string) => Promise<void>
  onDocumentSaved: () => Promise<void>
}

export function useDocumentEditor({
  document,
  canEdit,
  fetchSelectedDetail,
  onDocumentSaved,
}: Options) {
  const { t } = useTranslation()
  const [session, setSession] = useState<Session | null>(null)
  const enabled = canEdit && document.status === 'ready' && document.documentState === 'active'

  async function openEditor() {
    if (!enabled || session?.saving) return
    const loading = { document, original: null, error: null, saving: false }
    setSession(loading)
    try {
      const original = document.editorSource
        ? await documentsApi.getSourceText(document.editorSource.href)
        : await documentsApi.getEditorSourceText(document.id)
      setSession((current) => (current === loading ? { ...loading, original } : current))
    } catch {
      const message = t('documents.editor.loadFailed')
      setSession((current) => (current === loading ? { ...loading, error: message } : current))
    }
  }

  async function saveEditor(draft: string) {
    const opened = session?.document.editorSource
    if (!enabled || !opened || !session || session.saving || session.original === null) return
    const source = document.editorSource
    if (
      source?.href !== opened.href ||
      source.revision.document_id !== document.id ||
      source.revision.document_hint !== opened.revision.document_hint ||
      source.fileName !== opened.fileName
    ) {
      setSession({ ...session, error: t('documents.editor.sourceChanged') })
      return
    }
    setSession({ ...session, error: null, saving: true })
    try {
      const original = session.original
      // Textareas expose LF even when the file uses CRLF or mixed line endings.
      const endings = original.matchAll(/\r\n?|\n/g)
      const defaultEnding = original.match(/\r\n?|\n/)?.[0] ?? '\n'
      const text =
        (original.startsWith('\uFEFF') ? '\uFEFF' : '') +
        draft.replaceAll('\n', () => endings.next().value?.[0] ?? defaultEnding)
      await documentsApi.edit(opened.revision, opened.fileName, text)
    } catch (error) {
      const conflict = documentEditConflict(error)
      if (conflict) await fetchSelectedDetail(document.id).catch(() => {})
      const message =
        conflict === 'busy'
          ? t('documents.mutationConflict')
          : conflict === 'changed'
            ? t('documents.editor.sourceChanged')
            : t('documents.editor.saveFailed')
      setSession({ ...session, error: message })
      return
    }
    setSession(null)
    toast.success(t('documents.editor.saveSuccess'))
    await onDocumentSaved()
  }

  return {
    enabled,
    openEditor,
    saveEditor,
    session,
    closeEditor: () => {
      if (!session?.saving) setSession(null)
    },
  }
}
