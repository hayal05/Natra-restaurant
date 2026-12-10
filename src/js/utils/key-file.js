/**
 * Helpers for "Import key file" on the activation screen (P4-19). Plain functions so they run in Node
 * (scripts/test_key_file.mjs). The real check of the key is done by the backend (`activate`); this only avoids
 * sending an obviously wrong file into the key field.
 */

/** Same limit as the backend (`license::store::MAX_FILE_BYTES`). */
export const MAX_KEY_FILE_BYTES = 64 * 1024;

/**
 * Read the picked file as text. Throws an Error with a plain message for no file, an empty file, one that is
 * too big to be a license key, or one that is not text.
 * @param {{size: number, text: () => Promise<string>} | null | undefined} file
 * @returns {Promise<string>} the file's text, trimmed
 */
export async function readKeyFile(file) {
  if (!file) throw new Error("Choose the license key file first.");
  if (file.size === 0) throw new Error("That file is empty.");
  if (file.size > MAX_KEY_FILE_BYTES) {
    throw new Error(`That file is too big to be a license key (limit ${MAX_KEY_FILE_BYTES / 1024} KB).`);
  }
  const text = await file.text();
  if (text.includes("\u0000") || text.includes("\uFFFD")) {
    throw new Error("That file is not a text file, so it cannot be a license key.");
  }
  const trimmed = text.replace(/^\uFEFF/, "").trim();
  if (!trimmed) throw new Error("That file has no text in it.");
  return trimmed;
}
