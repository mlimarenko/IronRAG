import { Tabs as Primitive } from 'radix-ui'
import {
  forwardRef,
  useEffect,
  useRef,
  type ComponentPropsWithoutRef,
  type ComponentRef,
} from 'react'
import { classes } from './classes'
import { updateScrollEdges } from './scroll-edges'

export type TabsProps = Omit<ComponentPropsWithoutRef<typeof Primitive.Root>, 'orientation'>

export const Tabs = forwardRef<ComponentRef<typeof Primitive.Root>, TabsProps>(function Tabs(
  { className, onValueChange, ...props },
  ref,
) {
  const pendingSelection = useRef<string | null>(null)

  return (
    <Primitive.Root
      {...props}
      ref={ref}
      orientation="horizontal"
      className={classes('pui-tabs', className)}
      onValueChange={(next) => {
        if (!onValueChange || pendingSelection.current === next) return

        // A press can select on focus and again before the controlled value updates.
        pendingSelection.current = next
        queueMicrotask(() => {
          pendingSelection.current = null
        })
        onValueChange(next)
      }}
    />
  )
})

function revealTab(viewport: HTMLElement, tab: Element) {
  const bounds = viewport.getBoundingClientRect()
  const item = tab.getBoundingClientRect()
  if (item.left < bounds.left) {
    viewport.scrollBy({ left: item.left - bounds.left, behavior: 'instant' })
  } else if (item.right > bounds.right) {
    viewport.scrollBy({ left: item.right - bounds.right, behavior: 'instant' })
  }
}

export const TabsList = forwardRef<
  ComponentRef<typeof Primitive.List>,
  ComponentPropsWithoutRef<typeof Primitive.List>
>(function TabsList({ className, ...props }, ref) {
  const stripRef = useRef<HTMLDivElement>(null)
  const viewportRef = useRef<HTMLDivElement>(null)
  const pointerTabRef = useRef<Element | null>(null)

  useEffect(() => {
    const strip = stripRef.current
    const viewport = viewportRef.current
    const list = viewport?.firstElementChild
    if (!strip || !viewport || !list) return

    const updateEdges = () => updateScrollEdges(viewport, strip)

    const revealCurrent = () => {
      const focused = viewport.ownerDocument.activeElement?.closest('[role="tab"]')
      const current =
        focused && list.contains(focused) && focused !== pointerTabRef.current
          ? focused
          : list.querySelector('[role="tab"][aria-selected="true"]')
      if (current) revealTab(viewport, current)
      updateEdges()
    }

    revealCurrent()
    const resize = new ResizeObserver(revealCurrent)
    resize.observe(viewport)
    resize.observe(list)
    const selection = new MutationObserver(revealCurrent)
    selection.observe(list, { subtree: true, childList: true, attributeFilter: ['data-state'] })
    viewport.addEventListener('scroll', updateEdges, { passive: true })

    return () => {
      resize.disconnect()
      selection.disconnect()
      viewport.removeEventListener('scroll', updateEdges)
    }
  }, [])

  return (
    <div ref={stripRef} className="pui-tabs__strip">
      <div
        ref={viewportRef}
        className="pui-tabs__viewport"
        onPointerDownCapture={(event) => {
          if (event.button === 0 && event.target instanceof Element) {
            // A tap can leave :focus-visible set. Keep the actual input source.
            pointerTabRef.current = event.target.closest('[role="tab"]')
          }
        }}
        onKeyDownCapture={() => {
          pointerTabRef.current = null
        }}
        onBlurCapture={(event) => {
          if (event.target === pointerTabRef.current) pointerTabRef.current = null
        }}
        onFocusCapture={(event) => {
          const tab = event.target.closest('[role="tab"]')
          if (tab && event.currentTarget.contains(tab)) revealTab(event.currentTarget, tab)
        }}
      >
        <Primitive.List {...props} ref={ref} className={classes('pui-tabs__list', className)} />
      </div>
    </div>
  )
})

export const TabsTrigger = forwardRef<
  ComponentRef<typeof Primitive.Trigger>,
  ComponentPropsWithoutRef<typeof Primitive.Trigger>
>(function TabsTrigger({ className, ...props }, ref) {
  return (
    <Primitive.Trigger {...props} ref={ref} className={classes('pui-tabs__trigger', className)} />
  )
})

export const TabsContent = forwardRef<
  ComponentRef<typeof Primitive.Content>,
  ComponentPropsWithoutRef<typeof Primitive.Content>
>(function TabsContent({ className, ...props }, ref) {
  return (
    <Primitive.Content {...props} ref={ref} className={classes('pui-tabs__content', className)} />
  )
})
