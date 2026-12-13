import { useLayoutEffect, useRef, useState } from 'react'

export function useFormErrors() {
  const form = useRef<HTMLFormElement>(null)
  const [attempt, setAttempt] = useState(0)
  useLayoutEffect(() => {
    if (!attempt) return
    const invalid = form.current?.querySelector<HTMLElement>('[aria-invalid="true"]')
    const details = invalid?.closest('details')
    if (details) details.open = true
    invalid?.focus()
  }, [attempt])
  return {
    form,
    showErrors: attempt > 0,
    reportErrors: () => setAttempt((previous) => previous + 1),
  }
}
