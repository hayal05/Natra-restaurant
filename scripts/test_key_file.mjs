// Run: node scripts/test_key_file.mjs   (no dependencies)
import assert from "node:assert/strict";
import { readKeyFile, MAX_KEY_FILE_BYTES } from "../src/js/utils/key-file.js";

let n = 0;
const t = async (name, fn) => { await fn(); n += 1; };
const fake = (text, size = new TextEncoder().encode(text).length) => ({ size, text: async () => text });
const rejects = (p, re) => assert.rejects(p, (e) => re.test(e.message));

await t("limit matches the backend", () => assert.equal(MAX_KEY_FILE_BYTES, 64 * 1024));
await t("a good key file is returned trimmed", async () => {
  assert.equal(await readKeyFile(fake("  abc.def\r\n")), "abc.def");
  assert.equal(await readKeyFile(fake("\uFEFFabc.def\n")), "abc.def");
});
await t("no file / empty / only whitespace", async () => {
  await rejects(readKeyFile(null), /Choose the license key file/);
  await rejects(readKeyFile(undefined), /Choose the license key file/);
  await rejects(readKeyFile(fake("", 0)), /empty/);
  await rejects(readKeyFile(fake(" \n\t ")), /no text/);
});
await t("too big", async () => {
  await rejects(readKeyFile(fake("a", MAX_KEY_FILE_BYTES + 1)), /too big/);
  assert.equal(await readKeyFile(fake("a", MAX_KEY_FILE_BYTES)), "a"); // exactly the limit is fine
});
await t("not text", async () => {
  await rejects(readKeyFile(fake("ab\u0000cd")), /not a text file/);
  await rejects(readKeyFile(fake("ab\uFFFDcd")), /not a text file/);
});

console.log(`key file tests: ${n} groups passed`);
