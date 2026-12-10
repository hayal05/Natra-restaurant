// P5-12: static guard for scripts/backup_cloud.ps1 (PowerShell cannot run in the chat sandbox).
// Fails (exit 1) when the backup script could leak a password, switch TLS off, or lose the safety steps:
//  - a password/secret literal, a PGPASSWORD assignment, or a connection URI with user:password@;
//  - TLS not forced to verify-full, or sslmode=disable/allow/prefer/require, or -sslmode disable;
//  - the owner account name used as a default, or natra_app allowed;
//  - the custom dump format, the verify step (pg_restore --list), the .partial rename, the checksum,
//    the second-location copy with checksum compare, and the retention file pattern are all still there;
//  - retention deleting anything other than natra-*.dump.
// It also guards scripts/restore_drill.ps1 (P5-13): scratch-only, the live database refused, one DROP DATABASE.
// Run: node scripts/check_backup_script.mjs
import { readFileSync } from "node:fs";

const problems = [];
export function audit(text, name = "backup_cloud.ps1") {
  const out = [];
  const fail = (m) => out.push(`${name}: ${m}`);
  const code = text.split("\n").filter((l) => !/^\s*#/.test(l)).join("\n");
  if (/\bPGPASSWORD\s*=|\$env:PGPASSWORD\s*=|\[Environment\]::SetEnvironmentVariable\(\s*["']PGPASSWORD/i.test(code)) fail("sets PGPASSWORD (the script must never hold a password)");
  if (/\b(password|passwd|secret)\s*=\s*["'][^"']+["']/i.test(code)) fail("a password-looking literal");
  if (/postgres(ql)?:\/\/[^\s"']*:[^\s"'@]+@/i.test(code)) fail("a connection URI with a password in it");
  if (!/PGSSLMODE\s*=\s*"verify-full"/.test(code)) fail('TLS is not forced to PGSSLMODE = "verify-full"');
  if (/sslmode\s*=?\s*["']?(disable|allow|prefer|require|verify-ca)\b/i.test(code)) fail("a weaker sslmode than verify-full");
  if (!/PGSSLROOTCERT\s*=\s*\$CaFile/.test(code)) fail("the CA file is not passed as PGSSLROOTCERT");
  if (/raffadmin|postgres\s+superuser/i.test(code)) fail("names an owner/superuser account");
  if (!/\$User\s*-eq\s*"natra_app"/.test(code)) fail("no refusal of natra_app");
  if (!/--format=custom/.test(code)) fail("dump is not --format=custom");
  if (!/pg_restore.*--list|\$pgRestore\s+@\("--list"/.test(code)) fail("no pg_restore --list verification");
  if (!/\.partial/.test(code) || !/Move-Item[^\n]*\$part\b/.test(code)) fail("no .partial file + rename step");
  if (!/Get-FileHash[^\n]*SHA256/.test(code) || !/\$sSha\s*-ne\s*\$sha/.test(code)) fail("no SHA-256 compare after the second copy");
  if (!/Missing second location/.test(code)) fail("the second location is no longer required");
  if (!/exit 3/.test(code)) fail("a failed second copy no longer gives exit code 3");
  const removals = [...code.matchAll(/Remove-Item\s+-LiteralPath\s+([^\n]+)/g)].map((m) => m[1]);
  for (const r of removals) if (!/\$part\b|\$sPart\b|\.FullName|\$_|\$probe/.test(r)) fail(`Remove-Item of something unexpected: ${r.trim()}`);
  if (!/-Filter\s+"natra-\*\.dump"/.test(code)) fail('retention no longer filters on "natra-*.dump"');
  if (/Remove-Item[^\n]*-Recurse/i.test(code)) fail("Remove-Item -Recurse");
  if (/--dbname\s+\S*:\S*@/.test(code)) fail("password in --dbname");
  return out;
}

// -- P5-13: rules for scripts/restore_drill.ps1 (it drops a database, so it must be fenced in)
export function auditRestore(text, name = "restore_drill.ps1") {
  const out = [];
  const fail = (m) => out.push(`${name}: ${m}`);
  const code = text.split("\n").filter((l) => !/^\s*#/.test(l)).join("\n");
  if (/\bPGPASSWORD\s*=|\$env:PGPASSWORD\s*=/i.test(code)) fail("sets PGPASSWORD");
  if (/postgres(ql)?:\/\/[^\s"']*:[^\s"'@]+@/i.test(code)) fail("a connection URI with a password in it");
  if (!/\(scratch\|drill\|restore\|test\)/.test(code)) fail("the scratch-name rule (scratch|drill|restore|test) is gone");
  if (!/That is the LIVE database/.test(code) || !/NATRA_PG_HOST/.test(code) || !/NATRA_PG_DB/.test(code)) fail("the live-database refusal is gone");
  if (!/\^\[A-Za-z0-9_\]\+\$/.test(code)) fail("the database name is not restricted to letters, digits and underscore (quoting safety)");
  const drops = [...code.matchAll(/DROP DATABASE[^\n]*/g)];
  if (drops.length !== 1 || !/\$ScratchDb/.test(drops[0][0])) fail("DROP DATABASE must appear once and only with $ScratchDb");
  if (/DROP\s+(TABLE|SCHEMA|ROLE|OWNED)|TRUNCATE|DELETE\s+FROM/i.test(code)) fail("destructive SQL other than dropping the scratch database");
  if (!/--exit-on-error/.test(code)) fail("pg_restore without --exit-on-error");
  if (!/\$sha\s*-ne\s*\$m\.sha256/.test(code)) fail("the dump checksum is no longer compared with its manifest");
  if (/PGSSLMODE\s*=\s*"(disable|allow|require|verify-ca)"/i.test(code)) fail("a weak sslmode");
  if (!/PGSSLMODE\s*=\s*"verify-full"/.test(code)) fail("a non-local scratch server is no longer verify-full");
  if (!/\$isLocal/.test(code)) fail("no local-vs-remote check");
  if (!/exit 3|Stop-With 3/.test(code)) fail("different totals no longer give exit code 3");
  return out;
}

// -- the rules must really bite: each bad sample has to be caught
const good = readFileSync("scripts/backup_cloud.ps1", "utf8");
const bads = [
  ["password env", good.replace('PGAPPNAME = "natra-backup"', 'PGAPPNAME = "natra-backup"; $env:PGPASSWORD = "x"')],
  ["weak tls", good.replace('PGSSLMODE = "verify-full"', 'PGSSLMODE = "require"')],
  ["uri password", good + '\n$u = "postgresql://natra_backup:hunter2@host/db"\n'],
  ["owner account", good + '\n$o = "raffadmin"\n'],
  ["no verify", good.replace('"--list"', '"--version"').replace(/\$pgRestore @\("--version", \$part\)/, "")],
  ["recursive delete", good + "\nRemove-Item -LiteralPath $dir -Recurse -Force\n"],
];
for (const [label, text] of bads) {
  if (audit(text, label).length === 0) problems.push(`self-test: the audit did not catch "${label}"`);
}
// -- the real script
problems.push(...audit(good));
const drill = readFileSync("scripts/restore_drill.ps1", "utf8");
const drillBads = [
  ["no scratch rule", drill.replace("(scratch|drill|restore|test)", "(.*)")],
  ["no live refusal", drill.replace("That is the LIVE database", "nothing")],
  ["extra drop", drill + '\nInvoke-Native $psql @("--command", "DROP DATABASE live")\n'],
  ["password", drill + '\n$env:PGPASSWORD = "x"\n'],
  ["no exit-on-error", drill.replace("--exit-on-error", "--verbose")],
  ["no checksum compare", drill.replace("$sha -ne $m.sha256", "$false")],
];
for (const [label, text] of drillBads) {
  if (auditRestore(text, label).length === 0) problems.push(`self-test: the restore audit did not catch "${label}"`);
}
problems.push(...auditRestore(drill));

if (problems.length) {
  console.error("check_backup_script FAILED:\n - " + problems.join("\n - "));
  process.exit(1);
}
console.log("check_backup_script ok: backup (no password, TLS verify-full, verified dump, two locations, safe retention) and restore drill (scratch-only, live refused, checksum, totals).");
