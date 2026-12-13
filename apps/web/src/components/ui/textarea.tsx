import type * as React from 'react'
import { cn } from 'cn'

function Textarea({ className, ...props }: React.ComponentProps<'textarea'>) {
  return (
    <textarea
      data-slot="textarea"
      className={cn(
        'pui-input field-sizing-content enabled:hover:border-ring focus-visible:border-ring aria-invalid:border-destructive',
        className,
      )}
      {...props}
    />
  )
}

export { Textarea }
