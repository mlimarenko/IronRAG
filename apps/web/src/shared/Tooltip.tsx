import { Tooltip as Primitive } from 'radix-ui'
import { useEffect, useState, type ReactElement } from 'react'

const TOOLTIP_DELAY_MS = 300

function HintBubble({ text }: Readonly<{ text: string }>) {
  const [ready, setReady] = useState(false)
  useEffect(() => {
    // Radix dismisses on scroll. Let Tab scroll the trigger into view first.
    const frame = requestAnimationFrame(() => setReady(true))
    return () => cancelAnimationFrame(frame)
  }, [])

  return ready ? (
    <Primitive.Content className="tooltip" sideOffset={6} collisionPadding={8}>
      {text}
    </Primitive.Content>
  ) : null
}

export function Tooltip({
  content,
  children,
  disabled = false,
}: Readonly<{
  content: string
  children: ReactElement
  /** Suppress the hint when the surrounding layout already explains the action. */
  disabled?: boolean
}>) {
  const text = content.trim()
  if (disabled || !text) return children

  return (
    <Primitive.Provider delayDuration={TOOLTIP_DELAY_MS}>
      <Primitive.Root>
        <Primitive.Trigger asChild>{children}</Primitive.Trigger>
        <Primitive.Portal>
          <HintBubble text={text} />
        </Primitive.Portal>
      </Primitive.Root>
    </Primitive.Provider>
  )
}
