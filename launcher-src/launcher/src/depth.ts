// Water's own marks. A preset's level says how much of the card it asks for.
const levels: Record<string, number> = { 'low-vram': 22, 'max-fps': 38, performance: 54, balanced: 70, quality: 88 }

export const waterline = `<svg viewBox="0 0 240 12" preserveAspectRatio="none"><path d="M0 12V6c20-6 40-6 60 0s40 6 60 0 40-6 60 0 40 6 60 0v6z"/></svg>`

export function depthMark(id: string): string {
  const y = 44 - (levels[id] ?? 50) * 0.4
  return `<svg class="depth-mark" viewBox="0 0 48 48" aria-hidden="true"><path class="water" d="M4 ${y}c6.7-4 13.3-4 20 0s13.3 4 20 0V44H4z"/><rect x="4" y="4" width="40" height="40" rx="11"/></svg>`
}
