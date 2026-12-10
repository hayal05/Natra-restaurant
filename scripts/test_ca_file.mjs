// Run: node scripts/test_ca_file.mjs
import assert from "node:assert/strict";
import { readCaFile, caStateText, importedText, MAX_CA_FILE_BYTES } from "../src/js/utils/ca-file.js";

const fake = (bytes) => ({ size: bytes.length, arrayBuffer: async () => Uint8Array.from(bytes).buffer });

// 1. a normal file comes back as the same bytes
{
  const out = await readCaFile(fake([1, 2, 3, 0x30]));
  assert.ok(out instanceof Uint8Array);
  assert.deepEqual(Array.from(out), [1, 2, 3, 0x30]);
  console.log("ok 1 bytes");
}

// 2. no file, empty file, too big
{
  await assert.rejects(() => readCaFile(null), /Choose the CA certificate/);
  await assert.rejects(() => readCaFile(undefined), /Choose the CA certificate/);
  await assert.rejects(() => readCaFile(fake([])), /empty/);
  await assert.rejects(() => readCaFile({ size: MAX_CA_FILE_BYTES + 1, arrayBuffer: async () => new ArrayBuffer(0) }), /too big/);
  // exactly at the limit is allowed
  const edge = await readCaFile({ size: MAX_CA_FILE_BYTES, arrayBuffer: async () => new ArrayBuffer(MAX_CA_FILE_BYTES) });
  assert.equal(edge.length, MAX_CA_FILE_BYTES);
  assert.equal(MAX_CA_FILE_BYTES, 64 * 1024); // keep in step with the Rust constant
  console.log("ok 2 refusals + limit");
}

// 3. texts
{
  assert.match(caStateText("ready"), /imported/i);
  assert.match(caStateText("invalid"), /damaged/);
  assert.match(caStateText("missing"), /No certificate/);
  assert.match(caStateText(undefined), /No certificate/);
  assert.equal(importedText({ certificates: 1 }), "Certificate imported.");
  assert.equal(importedText({ certificates: 2 }), "Certificate imported (2 certificates).");
  assert.equal(importedText(null), "Certificate imported.");
  console.log("ok 3 texts");
}
console.log("all CA file tests passed");
