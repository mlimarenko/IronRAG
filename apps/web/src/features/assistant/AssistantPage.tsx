import { AlertTriangle, Bug, FileText, MessageSquarePlus, PanelLeft, Send } from 'lucide-react'
import { useCallback, useEffect, useId, useLayoutEffect, useMemo, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { useNavigate, useSearchParams } from 'react-router-dom'

import { useLibraryDeepLink } from '@/shared/hooks/useLibraryDeepLink'

import { usePreferences } from '@/app/preferences-context'
// The assistant must use the labels maintained by the AI configuration feature.
// eslint-disable-next-line no-restricted-imports
import { purposeLabel } from '@/features/admin/model/aiConfig'
import { countAvailableEvidenceRecords } from '@/features/assistant/components/assistant-page/assistantPageState'
import { useAssistantSession } from '@/features/assistant/components/assistant-page/useAssistantSession'
import { useCan } from '@/shared/auth/useCan'
import { useApp } from '@/shared/contexts/app-context'
import { ActionGroup, Button, Drawer, PageHeader, ScreenState } from '@/shared/ui'
import type { AssistantMessage } from '@/shared/types'

import { DebugPanel } from './DebugPanel'
import { EvidenceDrawer } from './EvidenceDrawer'
import { MessageBubble } from './MessageBubble'
import { SessionRail } from './SessionRail'

function latestInspectorTarget(messages: readonly AssistantMessage[]): {
  executionId: string | null
  evidence: NonNullable<AssistantMessage['evidence']> | null
} {
  const last = messages.at(-1)
  if (!last || last.role === 'user') return { executionId: null, evidence: null }
  // A submission whose result is unconfirmed has no durable execution to show,
  // and opening an older turn's details beside it would mislabel that data.
  if (last.outcomeUnconfirmed === true) return { executionId: null, evidence: null }
  // A hydrated failure carries no answer text but still names its execution.
  // A turn with neither text nor a failure marker is still pending.
  const terminal = last.content.trim().length > 0 || Boolean(last.failureCode)
  if (!terminal || !last.executionId) return { executionId: null, evidence: null }
  return { executionId: last.executionId, evidence: last.evidence ?? null }
}

type AssistantPanel =
  | { kind: 'history' }
  | { kind: 'details'; executionId: string }
  | { kind: 'sources'; messageId: string }

type ComposerState = {
  scope: string | null
  value: string
  error?: string
}

export default function AssistantPage() {
  const { t } = useTranslation()
  const { activeLibrary, activeWorkspace, locale, selectLibrary } = useApp()
  const { can, isAdmin } = useCan()
  const preferences = usePreferences()
  const navigate = useNavigate()
  const [params, setParams] = useSearchParams()
  // A ?lib= link now lands here too, not only on the AI configuration screen.
  useLibraryDeepLink({
    params,
    setParams,
    activeLibraryId: activeLibrary?.id,
    selectLibrary,
  })
  const queryReady = activeLibrary?.queryReady === true
  const assistant = useAssistantSession({
    workspaceId: activeWorkspace?.id ?? activeLibrary?.workspaceId,
    libraryId: queryReady ? activeLibrary.id : undefined,
    t,
  })
  const composerScope = activeLibrary?.id ?? null
  const [composerState, setComposerState] = useState<ComposerState>(() => ({
    scope: composerScope,
    value: params.get('prompt') ?? '',
  }))
  const composer = composerState.scope === composerScope ? composerState.value : ''
  const composerError = composerState.scope === composerScope ? composerState.error : undefined
  const composerErrorId = useId()
  const setComposer = useCallback(
    (value: string) => setComposerState({ scope: composerScope, value }),
    [composerScope],
  )
  const composerRef = useRef<HTMLTextAreaElement | null>(null)
  const resizeComposer = useCallback((element = composerRef.current) => {
    if (!element) return
    // The stylesheet owns the compact minimum and the viewport-relative cap.
    // Resetting to `auto` first lets a shrinking draft lose its old height;
    // the content height then wins wherever the cap allows it.
    element.style.height = 'auto'
    element.style.height = `${element.scrollHeight}px`
  }, [])
  // The field is replaced whenever the early returns swap to the chat surface,
  // so the sizing follows the node itself instead of one effect per draft value.
  const attachComposer = useCallback(
    (element: HTMLTextAreaElement | null) => {
      composerRef.current = element
      if (!element) return
      resizeComposer(element)
      let width = element.clientWidth
      let frame = 0
      const observer = new ResizeObserver(() => {
        // Defer to the next frame: writing the height in the observer's own
        // delivery would schedule another notification and trip the browser's
        // "undelivered notifications" loop warning.
        if (frame !== 0) return
        frame = requestAnimationFrame(() => {
          frame = 0
          if (!element.isConnected || element.clientWidth === width) return
          width = element.clientWidth
          resizeComposer(element)
        })
      })
      observer.observe(element)
      return () => {
        observer.disconnect()
        cancelAnimationFrame(frame)
      }
    },
    [resizeComposer],
  )
  useLayoutEffect(() => {
    resizeComposer()
  }, [composer, resizeComposer])
  const [panel, setPanel] = useState<AssistantPanel | null>(null)
  const closePanel = (kind: AssistantPanel['kind']) =>
    setPanel((current) => (current?.kind === kind ? null : current))
  const scrollRef = useRef<HTMLDivElement>(null)
  const followLatest = useRef(true)
  const previousSession = useRef(assistant.activeSession)
  const canManageSessions = can('library.edit')
  const canConfigureAi = can('ai.configure')
  const canDebug = isAdmin || preferences.devMode
  const inspector = useMemo(() => latestInspectorTarget(assistant.messages), [assistant.messages])
  const executionId = inspector.executionId
  const sessionsOpen = panel?.kind === 'history'
  const debugVisible = canDebug && panel?.kind === 'details' && panel.executionId === executionId
  // Async debug state can land after the selection changed; render it only when
  // it describes the same terminal execution in the same library.
  const inspectorContext =
    assistant.debugContext &&
    assistant.debugContext.executionId === executionId &&
    assistant.debugContext.libraryId === activeLibrary?.id
      ? assistant.debugContext
      : null
  const selectedEvidence =
    panel?.kind === 'sources'
      ? (assistant.messages.find((message) => message.id === panel.messageId)?.evidence ?? null)
      : null
  const activeSessionTitle = useMemo(() => {
    if (!assistant.activeSession) return t('assistant.title')
    return (
      assistant.sessions.find((session) => session.id === assistant.activeSession)?.title ||
      t('assistant.newDialog')
    )
  }, [assistant.activeSession, assistant.sessions, t])
  const lastMessage = assistant.messages.at(-1)
  const scrollSignature = `${assistant.messages.length}:${lastMessage?.id ?? ''}:${lastMessage?.content.length ?? 0}`

  useLayoutEffect(() => {
    const list = scrollRef.current
    if (previousSession.current !== assistant.activeSession) {
      previousSession.current = assistant.activeSession
      followLatest.current = true
    }
    if (list && followLatest.current) list.scrollTop = list.scrollHeight
  }, [assistant.activeSession, scrollSignature])

  useEffect(() => {
    if (!debugVisible || !executionId) return
    if (
      assistant.debugContext?.executionId === executionId ||
      assistant.debugLoadingId === executionId ||
      assistant.debugErrorExecutionId === executionId
    ) {
      return
    }
    void assistant.openDebugFor(executionId)
  }, [assistant, debugVisible, executionId])

  const send = useCallback(() => {
    const clearedDraft: ComposerState = { scope: composerScope, value: '' }
    if (
      assistant.sendQuestion(composer, {
        onSessionCreateFailure: (error) => {
          setComposerState((current) => {
            if (current.scope !== composerScope) return current
            return { ...current, value: current === clearedDraft ? composer : current.value, error }
          })
        },
      })
    ) {
      followLatest.current = true
      setComposerState(clearedDraft)
    }
  }, [assistant, composer, composerScope])

  const showSources = useCallback((message: AssistantMessage) => {
    if (message.evidence) setPanel({ kind: 'sources', messageId: message.id })
  }, [])

  const sessionRailProps = {
    activeId: assistant.activeSession,
    canManage: canManageSessions,
    disabled: assistant.isExecuting || assistant.isSessionMutationPending,
    error: Boolean(assistant.sessionsError),
    loading: assistant.sessionsLoading,
    locale,
    search: assistant.sessionSearch,
    sessions: assistant.sessions,
    onDelete: assistant.deleteSession,
    onRename: assistant.renameSession,
    onRetry: () => void assistant.refetchSessions(),
    onSearchChange: assistant.setSessionSearch,
    onSelect: (id: string) => {
      assistant.selectSession(id)
      setComposerState((current) =>
        current.error ? { scope: current.scope, value: current.value } : current,
      )
      closePanel('history')
    },
  }

  if (!activeLibrary) {
    return (
      <div className="state-card">
        <FileText size={22} />
        <div>
          <strong>{t('assistant.noLibrary')}</strong>
          <p>{t('assistant.noLibraryDesc')}</p>
          <Button size="sm" onClick={() => navigate('/documents')}>
            {t('assistant.goToDocuments')}
          </Button>
        </div>
      </div>
    )
  }

  if (!queryReady) {
    return (
      <>
        <PageHeader title={t('assistant.title')} description={t('assistant.subtitle')} />
        <div className="state-card state-card--error" role="alert">
          <AlertTriangle size={22} />
          <div>
            <strong>{t('assistant.queryNotReady')}</strong>
            {canConfigureAi && <p>{t('assistant.queryNotConfiguredHumanDesc')}</p>}
            {activeLibrary.missingBindingPurposes.length > 0 && (
              <p>
                {activeLibrary.missingBindingPurposes
                  .map((purpose) => purposeLabel(purpose, t))
                  .join(', ')}
              </p>
            )}
            {canConfigureAi && (
              <Button size="sm" onClick={() => navigate('/admin/ai')}>
                {t('assistant.goToAdmin')}
              </Button>
            )}
          </div>
        </div>
      </>
    )
  }

  if (assistant.libraryContentUnavailable) {
    return (
      <div className="state-card state-card--error" role="alert">
        <FileText size={22} />
        <div>
          <strong>{t('assistant.libraryContentUnavailable')}</strong>
          <p>{t('assistant.libraryContentUnavailableDesc')}</p>
          <Button size="sm" onClick={() => navigate('/documents')}>
            {t('assistant.goToDocuments')}
          </Button>
        </div>
      </div>
    )
  }

  return (
    <div className="assistant-layout page-fill">
      <section className="chat-surface">
        <header className="chat-toolbar">
          <h1 className="chat-toolbar__title" title={activeSessionTitle}>
            {activeSessionTitle}
          </h1>
          <Button
            className="chat-toolbar__history"
            size="sm"
            variant="ghost"
            aria-expanded={sessionsOpen}
            aria-haspopup="dialog"
            onClick={() => setPanel({ kind: 'history' })}
          >
            <PanelLeft size={16} />
            {t('assistant.sessions')}
          </Button>
          <ActionGroup className="chat-toolbar__actions" align="end">
            <Button
              size="sm"
              variant="ghost"
              disabled={assistant.isExecuting || assistant.isSessionMutationPending}
              onClick={() => {
                assistant.newSession()
                setPanel(null)
              }}
            >
              <MessageSquarePlus size={16} />
              {t('assistant.newSession')}
            </Button>
            {canDebug && executionId !== null && (
              <Button
                size="icon"
                variant={debugVisible ? 'secondary' : 'ghost'}
                aria-label={t('assistant.debug')}
                aria-expanded={debugVisible}
                aria-haspopup="dialog"
                title={t('assistant.debug')}
                onClick={() => setPanel({ kind: 'details', executionId })}
              >
                <Bug size={16} />
              </Button>
            )}
          </ActionGroup>
        </header>
        <div
          className="message-list"
          ref={scrollRef}
          onScroll={({ currentTarget: list }) => {
            followLatest.current = list.scrollHeight - list.clientHeight - list.scrollTop <= 48
          }}
        >
          {assistant.sessionLoading ||
          assistant.sessionLoadError ||
          assistant.messages.length === 0 ? (
            <div className="chat-empty">
              <ScreenState
                scenario={
                  assistant.sessionLoading
                    ? 'loading'
                    : assistant.sessionLoadError
                      ? 'error'
                      : 'empty'
                }
                emptyText={t('assistant.emptyTitle')}
                errorText={t('assistant.loadSessionsFailed')}
                onRetry={() => void assistant.refetchSession()}
              >
                {null}
              </ScreenState>
            </div>
          ) : (
            assistant.messages.map((message) => {
              return (
                <MessageBubble
                  key={message.id}
                  message={message}
                  sourceCount={countAvailableEvidenceRecords(message)}
                  onSources={() => showSources(message)}
                  onClarify={setComposer}
                  onRetry={
                    assistant.retryMessageId === message.id
                      ? () => {
                          assistant.retryQuestion(message.id)
                        }
                      : undefined
                  }
                  retryDisabled={!assistant.canSend}
                />
              )
            })
          )}
        </div>
        <div className="chat-composer">
          {composerError && (
            <p className="field-error" id={composerErrorId} role="alert">
              {composerError}
            </p>
          )}
          <div className="composer">
            <textarea
              ref={attachComposer}
              value={composer}
              onChange={(event) => setComposer(event.target.value)}
              onKeyDown={(event) => {
                if (event.key !== 'Enter' || event.shiftKey) return
                // Enter confirms an IME composition before the word is ready;
                // sending there would submit a half-typed question.
                if (event.nativeEvent.isComposing || event.nativeEvent.keyCode === 229) return
                event.preventDefault()
                send()
              }}
              placeholder={t('assistant.placeholder')}
              aria-label={t('assistant.placeholder')}
              aria-describedby={composerError ? composerErrorId : undefined}
              rows={2}
            />
            <Button
              size="icon"
              variant="primary"
              disabled={!composer.trim() || !assistant.canSend}
              onClick={send}
              aria-label={t('assistant.send')}
            >
              <Send size={17} />
            </Button>
          </div>
        </div>
      </section>
      {canDebug && (
        <Drawer
          open={debugVisible}
          onOpenChange={(open) => {
            if (!open) closePanel('details')
          }}
          title={t('assistant.debug')}
        >
          <DebugPanel
            executionId={executionId}
            context={inspectorContext}
            contextLoading={assistant.debugLoadingId === executionId && executionId !== null}
            contextError={
              assistant.debugErrorExecutionId === executionId ? assistant.debugError : null
            }
            evidence={inspector.evidence}
          />
        </Drawer>
      )}
      <SessionRail
        {...sessionRailProps}
        open={sessionsOpen}
        onOpenChange={(open) => {
          if (!open) closePanel('history')
        }}
      />
      <EvidenceDrawer
        evidence={selectedEvidence}
        open={selectedEvidence !== null}
        onOpenChange={(open) => {
          if (!open) closePanel('sources')
        }}
      />
    </div>
  )
}
