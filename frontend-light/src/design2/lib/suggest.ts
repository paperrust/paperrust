// Suggestions of the server that still change something: not yet set, and only objects this user can see. Pure functions.
import type { Document, DocumentSuggestions } from '../../api/v1'

const MAX_DATES = 3
export interface OpenSuggestions {
  tags: number[]
  correspondents: number[]
  document_types: number[]
  storage_paths: number[]
  dates: string[]
}

export function openSuggestions(
  s: DocumentSuggestions | null,
  d: Pick<Document, 'tags' | 'correspondent' | 'document_type' | 'storage_path' | 'created'>,
  known: { tags: (id: number) => boolean; correspondents: (id: number) => boolean; document_types: (id: number) => boolean; storage_paths: (id: number) => boolean },
): OpenSuggestions {
  return {
    tags: (s?.tags ?? []).filter((id) => !d.tags.includes(id) && known.tags(id)),
    correspondents: (s?.correspondents ?? []).filter((id) => id !== d.correspondent && known.correspondents(id)),
    document_types: (s?.document_types ?? []).filter((id) => id !== d.document_type && known.document_types(id)),
    storage_paths: (s?.storage_paths ?? []).filter((id) => id !== d.storage_path && known.storage_paths(id)),
    dates: [...new Set((s?.dates ?? []).map((x) => x.slice(0, 10)))].filter((x) => x !== (d.created ?? '').slice(0, 10)).slice(0, MAX_DATES),
  }
}
