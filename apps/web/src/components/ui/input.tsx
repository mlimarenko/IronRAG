import type * as React from 'react'
import { cn } from 'cn'

function Input({ className, type, ...props }: React.ComponentProps<'input'>) {
  return (
    <input
      type={type}
      data-slot="input"
      className={cn(
        'pui-input file:inline-flex file:h-6 file:border-0 file:bg-transparent file:text-sm file:font-medium file:text-foreground enabled:hover:border-ring focus-visible:border-ring aria-invalid:border-destructive',
        className,
      )}
      {...props}
    />
  )
}

export { Input }
