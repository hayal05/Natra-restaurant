/**
 * Helpers for the "Database certificate" file picker (P3-10). Plain functions so they can be
 * run in Node (scripts/test_ca_file.mjs). The real check of the certificate is done by the
 * backend (`import_sync_ca`); this only avoids sending an obviously wrong file.
 */

/** Same limit as the backend (`sync::config::MAX_CA_FILE_BYTES`). */
export const MAX_CA_FILE_BYTES = 64 * 1024;

/**
 * Read the picked file into bytes. Throws an Error with a plain message for no file, an empty
 * file or one that is too big to be a CA certificate.
 * @param {{size: number, arrayBuffer: () => Promise<ArrayBuffer>} | null | undefined} file
 * @returns {Promise<Uint8Array>}
 */
export async function readCaFile(file) {
  if (!file) throw new Error("Choose the CA certificate file first.");
  if (file.size === 0) throw new Error("That file is empty.");
  if (file.size > MAX_CA_FILE_BYTES) {
    throw new Error(`That file is too big to be a CA certificate (limit ${MAX_CA_FILE_BYTES / 1024} KB).`);
  }
  return new Uint8Array(await file.arrayBuffer());
}

/**
 * Words for the state returned by `sync_config_status().ca`.
 * @param {string} state "missing" | "ready" | "invalid"
 */
export function caStateText(state) {
  switch (state) {
    case "ready":
      return "Certificate imported.";
    case "invalid":
      return "The stored certificate file is damaged. Import it again.";
    default:
      return "No certificate imported yet.";
  }
}

/** Message after a successful import. */
export function importedText(result) {
  const n = result && Number.isInteger(result.certificates) ? result.certificates : 1;
  return n === 1 ? "Certificate imported." : `Certificate imported (${n} certificates).`;
}
