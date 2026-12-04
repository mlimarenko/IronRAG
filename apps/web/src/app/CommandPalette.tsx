import { useEffect, useId, useMemo, useRef, useState } from 'react'
import { Code2, Command, FilePlus2, Moon, type LucideIcon } from 'lucide-react'
import { useNavigate } from 'react-router-dom'
import { useTranslation } from 'react-i18next'
import { useApp } from '@/shared/contexts/app-context'
import { adminNav, mainNav } from './navigation'
import { usePreferences } from './preferences-context'
import { Badge, Modal, SearchBox } from '@/shared/ui'

type PaletteCommand = {
  label: string
  category?: string
  state?: string
  stateTone?: 'neutral' | 'ready'
  icon: LucideIcon
  run: () => void | Promise<void>
}

export function CommandPalette({
  open,
  onOpenChange,
}: Readonly<{
  open: boolean
  onOpenChange: (open: boolean) => void
}>) {
  const { t } = useTranslation()
  const navigate = useNavigate()
  const { role, theme, setTheme, devMode, setDevMode } = usePreferences()
  const { workspaces, libraries, setActiveWorkspace, setActiveLibrary } = useApp()
  const [query, setQuery] = useState('')
  const [active, setActive] = useState(0)
  const inputRef = useRef<HTMLInputElement>(null)
  const listboxId = useId()
  const commands = useMemo(() => {
    const themeLabel = {
      dark: t('common.themeDark'),
      light: t('common.themeLight'),
      system: t('common.themeSystem'),
    }[theme]
    // Derived from the sidebar tables rather than restated here: a second copy
    // drifted, and the palette ended up offering the assistant under a
    // different icon than the sidebar while reaching only one of the eight
    // administration screens.
    const core: PaletteCommand[] = [
      ...mainNav.map(([route, labelKey, icon]) => ({
        label: t(labelKey),
        category: t('shell.navigation'),
        icon,
        run: () => navigate(route),
      })),
      {
        label: t('documents.add'),
        category: t('nav.documents'),
        icon: FilePlus2,
        run: () => navigate('/documents?upload=1'),
      },
      {
        label: t('shell.devMode'),
        state: devMode ? t('common.on') : t('common.off'),
        stateTone: devMode ? 'ready' : 'neutral',
        icon: Code2,
        run: () => setDevMode(!devMode),
      },
      {
        label: t('common.theme'),
        state: themeLabel,
        stateTone: 'neutral',
        icon: Moon,
        run: () => setTheme(theme === 'dark' ? 'light' : 'dark'),
      },
    ]
    if (role === 'admin')
      core.push(
        ...adminNav.flatMap(([groupLabelKey, entries]) =>
          entries.map(([route, labelKey, icon]) => ({
            label: t(labelKey),
            category: `${t('nav.admin')} · ${t(groupLabelKey)}`,
            icon,
            run: () => navigate(route),
          })),
        ),
      )
    const workspaceCommands: PaletteCommand[] = workspaces.map((workspace) => ({
      label: workspace.name,
      category: t('common.workspace'),
      icon: Command,
      run: () => setActiveWorkspace(workspace),
    }))
    const libraryCommands: PaletteCommand[] = libraries.map((library) => ({
      label: library.name,
      category: t('common.library'),
      icon: Command,
      run: () => {
        void setActiveLibrary(library)
      },
    }))
    return [...core, ...workspaceCommands, ...libraryCommands]
  }, [
    t,
    navigate,
    role,
    theme,
    setTheme,
    devMode,
    setDevMode,
    workspaces,
    libraries,
    setActiveWorkspace,
    setActiveLibrary,
  ])
  const filtered = commands.filter((item) =>
    `${item.label} ${item.category ?? ''} ${item.state ?? ''}`
      .toLowerCase()
      .includes(query.toLowerCase()),
  )
  const activeIndex = Math.min(active, filtered.length - 1)
  const activeOptionId = activeIndex >= 0 ? `${listboxId}-${activeIndex}` : undefined

  useEffect(() => {
    if (open && activeOptionId) {
      document.getElementById(activeOptionId)?.scrollIntoView?.({ block: 'nearest' })
    }
  }, [activeOptionId, open])
  const onQueryChange = (value: string) => {
    setQuery(value)
    setActive(0)
  }

  const select = (index: number) => {
    const item = filtered[index]
    if (!item) return
    void item.run()
    onOpenChange(false)
    onQueryChange('')
  }

  return (
    <Modal
      open={open}
      onOpenChange={onOpenChange}
      title={t('common.search')}
      initialFocus={inputRef}
    >
      <SearchBox
        ref={inputRef}
        role="combobox"
        aria-label={t('common.search')}
        aria-autocomplete="list"
        aria-expanded={filtered.length > 0}
        aria-controls={listboxId}
        aria-activedescendant={activeOptionId}
        value={query}
        onChange={onQueryChange}
        onKeyDown={(event) => {
          if (event.nativeEvent.isComposing || filtered.length === 0) return
          if (event.key === 'ArrowDown') {
            event.preventDefault()
            setActive(Math.min(activeIndex + 1, filtered.length - 1))
          } else if (event.key === 'ArrowUp') {
            event.preventDefault()
            setActive(Math.max(0, activeIndex - 1))
          } else if (event.key === 'Enter') {
            event.preventDefault()
            select(activeIndex)
          }
        }}
        placeholder={t('shell.command')}
      />
      <div
        className="command-list"
        role="listbox"
        id={listboxId}
        aria-label={t('common.search')}
        hidden={filtered.length === 0}
      >
        {filtered.map((item, index) => (
          <button
            type="button"
            key={`${item.category ?? ''}-${item.label}`}
            id={`${listboxId}-${index}`}
            tabIndex={-1}
            className={index === activeIndex ? 'is-active' : ''}
            onMouseEnter={() => setActive(index)}
            onClick={() => select(index)}
            role="option"
            aria-selected={index === activeIndex}
          >
            <item.icon size={17} aria-hidden="true" />
            <span>{item.label}</span>
            <span className="flex items-center justify-end gap-2">
              {item.category && <small>{item.category}</small>}
              {item.state && <Badge tone={item.stateTone}>{item.state}</Badge>}
            </span>
          </button>
        ))}
      </div>
      {filtered.length === 0 && <p role="status">{t('common.noMatches')}</p>}
    </Modal>
  )
}
