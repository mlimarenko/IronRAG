import { Edit3, Search, Trash2 } from 'lucide-react'
import { useEffect, useId, useMemo, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'

import { Button, Drawer, IconButton, Modal, ScreenState } from '@/shared/ui'
import type { AssistantSession } from '@/shared/types'

type SessionBucket = 'today' | 'yesterday' | 'earlier'

// Spelled out rather than assembled as `assistant.${bucket}`: a key built from
// a template makes every sibling in the namespace look reachable to the i18n
// audit, which is how the assistant namespace accumulated dead entries.
const SESSION_BUCKET_LABEL_KEYS: Readonly<Record<SessionBucket, string>> = {
  today: 'assistant.today',
  yesterday: 'assistant.yesterday',
  earlier: 'assistant.earlier',
}

const SESSION_BUCKETS = [
  'today',
  'yesterday',
  'earlier',
] as const satisfies readonly SessionBucket[]

type SessionRailProps = Readonly<{
  activeId: string | null
  canManage: boolean
  disabled: boolean
  error: boolean
  loading: boolean
  locale: string
  open: boolean
  search: string
  sessions: AssistantSession[]
  onDelete: (id: string) => void
  onOpenChange: (open: boolean) => void
  onRename: (id: string, title: string) => void
  onRetry: () => void
  onSearchChange: (value: string) => void
  onSelect: (id: string) => void
}>

const DAY_MS = 86_400_000

function sessionBucket(updatedAt: string, now = new Date()): SessionBucket {
  const timestamp = Date.parse(updatedAt)
  if (!Number.isFinite(timestamp)) return 'earlier'
  const todayStart = new Date(now.getFullYear(), now.getMonth(), now.getDate()).getTime()
  if (timestamp >= todayStart) return 'today'
  if (timestamp >= todayStart - DAY_MS) return 'yesterday'
  return 'earlier'
}

function relativeSessionTime(updatedAt: string, locale: string): string {
  const updatedMs = Date.parse(updatedAt)
  if (!Number.isFinite(updatedMs)) return ''
  const elapsedMs = updatedMs - Date.now()
  const elapsedMinutes = Math.round(elapsedMs / 60_000)
  const formatter = new Intl.RelativeTimeFormat(locale, { numeric: 'auto' })
  if (Math.abs(elapsedMinutes) < 60) return formatter.format(elapsedMinutes, 'minute')
  const elapsedHours = Math.round(elapsedMinutes / 60)
  if (Math.abs(elapsedHours) < 24) return formatter.format(elapsedHours, 'hour')
  return formatter.format(Math.round(elapsedHours / 24), 'day')
}

export function SessionRail({
  activeId,
  canManage,
  disabled,
  error,
  loading,
  locale,
  open,
  search,
  sessions,
  onDelete,
  onOpenChange,
  onRename,
  onRetry,
  onSearchChange,
  onSelect,
}: SessionRailProps) {
  const { t } = useTranslation()
  const disabledHintId = useId()
  const [renameDraft, setRenameDraft] = useState<{ sessionId: string; title: string } | null>(null)
  if (!open && renameDraft !== null) setRenameDraft(null)
  const [deleteTarget, setDeleteTarget] = useState<AssistantSession | null>(null)
  const returnFocusRenameId = useRef<string | null>(null)
  const renameTriggerId = (sessionId: string) => `${disabledHintId}-rename-session-${sessionId}`
  const disabledExplanation = disabled ? t('assistant.sessionActionsDisabled') : undefined
  const disabledExplanationId = disabled ? `${disabledHintId}-session-actions-disabled` : undefined
  const filteredSessions = useMemo(() => {
    const query = search.trim().toLocaleLowerCase(locale)
    if (!query) return sessions
    return sessions.filter((session) =>
      (session.title || t('assistant.untitledSession')).toLocaleLowerCase(locale).includes(query),
    )
  }, [locale, search, sessions, t])
  const groups = useMemo(
    () =>
      SESSION_BUCKETS.map((id) => ({
        id,
        sessions: filteredSessions.filter((session) => sessionBucket(session.updatedAt) === id),
      })),
    [filteredSessions],
  )

  const startRename = (session: AssistantSession) => {
    setRenameDraft({
      sessionId: session.id,
      title: session.title || t('assistant.untitledSession'),
    })
  }

  const cancelRename = () => {
    if (renameDraft) returnFocusRenameId.current = renameTriggerId(renameDraft.sessionId)
    setRenameDraft(null)
  }

  useEffect(() => {
    if (renameDraft !== null) return
    const triggerId = returnFocusRenameId.current
    if (!triggerId) return
    returnFocusRenameId.current = null
    if (open) document.getElementById(triggerId)?.focus()
  }, [open, renameDraft])

  const submitRename = (session: AssistantSession) => {
    if (renameDraft?.sessionId !== session.id) return
    const title = renameDraft.title.trim()
    if (title && title !== session.title) onRename(session.id, title)
    setRenameDraft(null)
  }

  return (
    <>
      <Drawer
        open={open}
        onOpenChange={onOpenChange}
        title={t('assistant.sessions')}
        onEscapeKeyDown={(event) => {
          // Radix listens on the document in the capture phase, so the inline
          // rename input never sees Escape first. Cancelling the edit here
          // keeps the first Escape from dismissing History.
          if (renameDraft === null) return
          event.preventDefault()
          cancelRename()
        }}
      >
        <aside className="session-rail" aria-label={t('assistant.sessions')}>
          <label className="search-box session-search">
            <Search size={15} />
            <input
              className="input"
              aria-label={t('assistant.searchSessions')}
              value={search}
              placeholder={t('assistant.searchSessions')}
              onChange={(event) => onSearchChange(event.target.value)}
            />
          </label>
          {disabledExplanation && (
            <output className="field-hint session-rail__hint" id={disabledExplanationId}>
              {disabledExplanation}
            </output>
          )}

          {loading && sessions.length === 0 && (
            <div className="session-group" aria-live="polite">
              <span>{t('common.loading')}</span>
            </div>
          )}
          {error && sessions.length === 0 && (
            <div className="verification-warnings" role="alert">
              <strong>{t('assistant.loadSessionsFailed')}</strong>
              <Button size="sm" onClick={onRetry}>
                {t('common.tryAgain')}
              </Button>
            </div>
          )}
          {!loading && !error && filteredSessions.length === 0 && (
            <ScreenState
              scenario="empty"
              emptyText={search.trim() ? t('assistant.noSessionsMatch') : t('assistant.noSessions')}
              emptyHint={
                search.trim() ? t('assistant.noSessionsMatchDesc') : t('assistant.noSessionsDesc')
              }
            >
              {null}
            </ScreenState>
          )}

          {groups.map((group) =>
            group.sessions.length > 0 ? (
              <div className="session-group" key={group.id}>
                <span>{t(SESSION_BUCKET_LABEL_KEYS[group.id])}</span>
                {group.sessions.map((session) => {
                  const editing = renameDraft?.sessionId === session.id ? renameDraft : null
                  const relativeTime = relativeSessionTime(session.updatedAt, locale)
                  const sessionTitle = session.title || t('assistant.untitledSession')
                  const metaId = `${disabledHintId}-session-meta-${session.id}`
                  return (
                    <div
                      className={`session-row ${session.id === activeId ? 'is-active' : ''}`}
                      key={session.id}
                    >
                      {editing ? (
                        <form
                          onSubmit={(event) => {
                            event.preventDefault()
                            submitRename(session)
                          }}
                        >
                          <input
                            autoFocus
                            className="input"
                            aria-label={t('assistant.renameSession')}
                            value={editing.title}
                            onChange={(event) =>
                              setRenameDraft({ ...editing, title: event.target.value })
                            }
                          />
                        </form>
                      ) : (
                        <button
                          className="session-row__select"
                          type="button"
                          disabled={disabled}
                          title={disabledExplanation}
                          aria-label={sessionTitle}
                          aria-describedby={
                            [disabledExplanationId, metaId].filter(Boolean).join(' ') || undefined
                          }
                          onClick={() => onSelect(session.id)}
                        >
                          <strong>{sessionTitle}</strong>
                          <small id={metaId}>
                            {t('assistant.turnCount', { count: session.turnCount })}
                            {relativeTime ? ` · ${relativeTime}` : ''}
                          </small>
                        </button>
                      )}
                      {canManage && !editing && (
                        <span className="session-actions">
                          <IconButton
                            id={renameTriggerId(session.id)}
                            label={t('assistant.renameSession')}
                            disabled={disabled}
                            title={disabledExplanation}
                            aria-describedby={disabledExplanationId}
                            onClick={() => startRename(session)}
                          >
                            <Edit3 size={13} />
                          </IconButton>
                          <IconButton
                            label={t('assistant.deleteSession')}
                            disabled={disabled}
                            title={disabledExplanation}
                            aria-describedby={disabledExplanationId}
                            onClick={() => setDeleteTarget(session)}
                          >
                            <Trash2 size={13} />
                          </IconButton>
                        </span>
                      )}
                    </div>
                  )
                })}
              </div>
            ) : null,
          )}
        </aside>
      </Drawer>
      <Modal
        open={deleteTarget !== null}
        onOpenChange={(open) => !open && setDeleteTarget(null)}
        title={t('assistant.deleteSession')}
        description={
          deleteTarget
            ? t('assistant.deleteSessionConfirm', {
                title: deleteTarget.title || t('assistant.untitledSession'),
              })
            : undefined
        }
        footer={
          <>
            <Button onClick={() => setDeleteTarget(null)}>{t('common.cancel')}</Button>
            <Button
              variant="danger"
              disabled={disabled}
              title={disabledExplanation}
              onClick={() => {
                if (!deleteTarget) return
                onDelete(deleteTarget.id)
                setDeleteTarget(null)
              }}
            >
              {t('common.delete')}
            </Button>
          </>
        }
      >
        <span />
      </Modal>
    </>
  )
}
