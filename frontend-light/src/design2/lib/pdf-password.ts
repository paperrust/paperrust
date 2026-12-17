// Password-protected PDFs in the workspace preview: what a pdf.js load error means for the prompt.
// pdf.js rejects with a PasswordException (code 1 = password needed, 2 = password incorrect).

export type PdfLoadFailure = 'password' | 'wrong-password' | 'failed'

/** `tried` = a password was already passed to this load attempt */
export function classifyPdfError(e: unknown, tried: boolean): PdfLoadFailure {
  const err = e as { name?: string; code?: number } | null
  if (err?.name !== 'PasswordException') return 'failed'
  return tried || err.code === 2 ? 'wrong-password' : 'password'
}
