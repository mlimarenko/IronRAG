export function updateScrollEdges(viewport: HTMLElement, indicator = viewport) {
  const position = Math.abs(viewport.scrollLeft)
  const end = viewport.scrollWidth - viewport.clientWidth
  indicator.toggleAttribute('data-overflow-start', position > 1)
  indicator.toggleAttribute('data-overflow-end', position < end - 1)
}
