import { SearchBox, TextField } from '@/components/ui'
import { Edit3, Trash2 } from 'lucide-react'
import { useEffect, useId, useMemo, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'

import {
  ActionGroup,
  Button,
  ConfirmDialog,
  Drawer,
  ErrorState,
  IconButton,
  LoadingState,
  ScreenState,
} from '@/shared/ui'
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
  const [deleteTarget, setDeleteTarget] = useState<AssistantSession | null>(null)
  if (!open || !canManage) {
    if (renameDraft !== null) setRenameDraft(null)
    if (deleteTarget !== null) setDeleteTarget(null)
  }
  const searchInput = useRef<HTMLInputElement>(null)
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

  const finishRename = () => {
    if (renameDraft) returnFocusRenameId.current = renameTriggerId(renameDraft.sessionId)
    setRenameDraft(null)
  }

  useEffect(() => {
    if (renameDraft !== null || (disabled && open)) return
    const triggerId = returnFocusRenameId.current
    if (!triggerId) return
    returnFocusRenameId.current = null
    if (open) (document.getElementById(triggerId) ?? searchInput.current)?.focus()
  }, [disabled, open, renameDraft])

  return (
    <>
      <Drawer
        open={open}
        onOpenChange={onOpenChange}
        title={t('assistant.sessions')}
        onEscapeKeyDown={(event) => {
          // A fast Escape can reach the drawer before Radix registers the new layer.
          if (deleteTarget) {
            event.preventDefault()
            setDeleteTarget(null)
            return
          }
          if (renameDraft === null) return
          event.preventDefault()
          finishRename()
        }}
      >
        <aside className="session-rail" aria-label={t('assistant.sessions')}>
          <SearchBox
            ref={searchInput}
            value={search}
            placeholder={t('assistant.searchSessions')}
            onChange={onSearchChange}
          />
          {disabledExplanation && (
            <output className="field-hint session-rail__hint" id={disabledExplanationId}>
              {disabledExplanation}
            </output>
          )}

          {loading && !error && sessions.length === 0 && <LoadingState />}
          {error && (
            <ErrorState
              title={t('assistant.loadSessionsFailed')}
              onRetry={onRetry}
              retrying={loading}
            />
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
                  const newTitle = editing?.title.trim()
                  const canSave = !disabled && newTitle && newTitle !== sessionTitle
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
                            if (!canSave) return
                            onRename(session.id, newTitle)
                            finishRename()
                          }}
                        >
                          <TextField
                            autoFocus
                            label={t('assistant.renameSession')}
                            disabled={disabled}
                            value={editing.title}
                            onChange={(event) =>
                              setRenameDraft({ ...editing, title: event.target.value })
                            }
                          />
                          <ActionGroup align="end">
                            <Button size="sm" onClick={finishRename}>
                              {t('common.cancel')}
                            </Button>
                            <Button type="submit" size="sm" variant="default" disabled={!canSave}>
                              {t('common.save')}
                            </Button>
                          </ActionGroup>
                        </form>
                      ) : (
                        <button
                          className="session-row__select"
                          type="button"
                          disabled={disabled}
                          aria-current={session.id === activeId ? 'true' : undefined}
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
                            hint={false}
                            disabled={disabled}
                            aria-describedby={disabledExplanationId}
                            onClick={() => startRename(session)}
                          >
                            <Edit3 size={13} />
                          </IconButton>
                          <IconButton
                            label={t('assistant.deleteSession')}
                            hint={false}
                            disabled={disabled}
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
      {deleteTarget && (
        <ConfirmDialog
          label={t('assistant.deleteSession')}
          action={t('common.delete')}
          description={t('assistant.deleteSessionConfirm', {
            title: deleteTarget.title || t('assistant.untitledSession'),
          })}
          disabled={disabled}
          fallbackFocus={() => searchInput.current}
          onClose={() => setDeleteTarget(null)}
          onConfirm={() => {
            onDelete(deleteTarget.id)
            setDeleteTarget(null)
          }}
        />
      )}
    </>
  )
}
