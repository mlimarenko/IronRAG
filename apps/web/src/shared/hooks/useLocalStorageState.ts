import { useCallback, useEffect, useState, type Dispatch, type SetStateAction } from 'react'

type UseLocalStorageStateOptions<T> = {
  key: string
  defaultValue: T
  parse: (raw: unknown) => T
}

function readLocalStorageState<T>({ key, defaultValue, parse }: UseLocalStorageStateOptions<T>): T {
  if (typeof window === 'undefined') return defaultValue
  try {
    const raw = window.localStorage.getItem(key)
    return raw == null ? defaultValue : parse(JSON.parse(raw))
  } catch {
    return defaultValue
  }
}

export function useLocalStorageState<T>(
  options: UseLocalStorageStateOptions<T>,
): [T, Dispatch<SetStateAction<T>>] {
  const { key, defaultValue, parse } = options
  const [stored, setStored] = useState(() => ({
    key,
    value: readLocalStorageState({ key, defaultValue, parse }),
  }))
  const value =
    stored.key === key ? stored.value : readLocalStorageState({ key, defaultValue, parse })

  const update = useCallback<Dispatch<SetStateAction<T>>>(
    (next) => {
      setStored((current) => {
        const base =
          current.key === key ? current.value : readLocalStorageState({ key, defaultValue, parse })
        const resolved = typeof next === 'function' ? (next as (previous: T) => T)(base) : next
        return { key, value: resolved }
      })
    },
    [defaultValue, key, parse],
  )

  useEffect(() => {
    if (typeof window === 'undefined') return
    // A key change is a different owner's preferences; never write the
    // previous state under the new key before that owner's value is loaded.
    if (stored.key !== key) return
    try {
      window.localStorage.setItem(key, JSON.stringify(stored.value))
    } catch {
      // Persistence is optional; blocked or full storage must not break the UI.
    }
  }, [key, stored])

  return [value, update]
}
