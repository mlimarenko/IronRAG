export function downloadBlob(blob: Blob, fileName = '') {
  const href = URL.createObjectURL(blob)
  try {
    const anchor = document.createElement('a')
    anchor.href = href
    anchor.download = fileName
    anchor.click()
  } finally {
    URL.revokeObjectURL(href)
  }
}
